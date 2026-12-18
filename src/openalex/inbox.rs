use std::{collections::HashSet, sync::mpsc};

use futures_util::future::{Either, select};
use time::Date;
use tokio::sync::watch;

use super::{DiscoveryError, MAX_PARALLEL_PDFS, PAGE_SIZE, Paper, SEARCH_LIMIT, Worker, works};
use crate::discovery::OpenAlexFilter;

#[derive(Clone, Debug)]
pub struct ArrivalRequest {
    pub generation: u64,
    pub filter: OpenAlexFilter,
    pub from: Date,
    pub through: Date,
    pub start: usize,
    pub known: HashSet<String>,
}

#[derive(Debug)]
pub struct ArrivalCompletion {
    pub generation: u64,
    pub result: Result<ArrivalBatch, DiscoveryError>,
}

#[derive(Debug, Default)]
pub struct ArrivalBatch {
    pub papers: Vec<Paper>,
    pub matched_known: Vec<String>,
    /// Raw work offset in the same inclusive date window, independent of the page cache.
    pub next: Option<usize>,
}

impl ArrivalRequest {
    fn url(&self) -> reqwest::Url {
        let mut url = works::page_url(Some(self.filter), Some(self.from), self.through, self.start);
        url.query_pairs_mut()
            .append_pair("sort", "publication_date:desc");

        url
    }
}

impl Worker {
    pub(super) async fn run_arrivals(
        &mut self,
        mut incoming: watch::Receiver<Option<ArrivalRequest>>,
        outgoing: mpsc::Sender<ArrivalCompletion>,
    ) {
        while incoming.changed().await.is_ok() {
            loop {
                let Some(request) = incoming.borrow_and_update().clone() else {
                    break;
                };

                let generation = request.generation;
                let changed = std::pin::pin!(incoming.changed());
                let pending = std::pin::pin!(self.arrivals(request));

                match select(changed, pending).await {
                    Either::Left((Ok(()), _)) => continue,
                    Either::Left((Err(_), _)) => return,
                    Either::Right((result, _)) => {
                        if outgoing
                            .send(ArrivalCompletion { generation, result })
                            .is_err()
                        {
                            return;
                        }
                        break;
                    }
                }
            }
        }
    }

    async fn arrivals(&mut self, request: ArrivalRequest) -> Result<ArrivalBatch, DiscoveryError> {
        if request.from > request.through || request.start >= SEARCH_LIMIT {
            return Err("Invalid OpenAlex date window or offset.".into());
        }

        let url = request.url();

        // Refresh at each page boundary. Only lazy batches within that page
        // may reuse metadata, so a new check today can see late additions.
        if request.start.is_multiple_of(PAGE_SIZE) || !self.pages.contains(&url) {
            let page = self.shared.load_page(url.clone()).await?;
            self.pages.put(url.clone(), page);
        }

        let page = self.pages.get(&url).expect("loaded arrivals");
        let mut batch = ArrivalBatch::default();
        let mut seen = HashSet::new();
        let include = |work: &works::Work| {
            let Some(date) = work.publication_date() else {
                return false;
            };
            if !(request.from..=request.through).contains(&date) {
                return false;
            }

            let key = work.key().expect("checked work identifier");
            if !seen.insert(key.to_owned()) {
                return false;
            }
            if request.known.contains(key) {
                batch.matched_known.push(key.to_owned());
                return false;
            }

            true
        };

        let offset = self
            .shared
            .verify_batch(page, request.start, MAX_PARALLEL_PDFS, include, |paper| {
                batch.papers.push(paper)
            })
            .await;
        batch.next = page.next(request.start, offset);
        Ok(batch)
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, rc::Rc};

    use serde_json::json;
    use time::Month;

    use super::*;
    use crate::{
        openalex::{Quota, Shared},
        paper::PaperId,
        pdf::PdfCache,
    };

    fn request() -> ArrivalRequest {
        ArrivalRequest {
            generation: 17,
            filter: OpenAlexFilter::Field("17"),
            from: Date::from_calendar_date(2026, Month::December, 10).unwrap(),
            through: Date::from_calendar_date(2026, Month::December, 17).unwrap(),
            start: 0,
            known: HashSet::from(["W1".into()]),
        }
    }

    #[test]
    fn cancelling_either_queue_preserves_the_other_completion() {
        use crate::{
            discovery::{Query, Request, Route},
            openalex::{API_TIMEOUT, Client, RATE_LIMIT},
        };

        let directory = tempfile::tempdir().unwrap();
        let client = Client::start(PdfCache::new(directory.path().to_owned())).unwrap();
        client.quota.observe(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            &Default::default(),
            0,
        );

        client.submit_arrivals(request()).unwrap();
        client.cancel();
        let batch = client.batches.recv_timeout(API_TIMEOUT).unwrap();
        assert_eq!(batch.generation, request().generation);
        assert_eq!(
            batch.result.unwrap_err(),
            DiscoveryError::Failed(RATE_LIMIT.into())
        );

        let browse = Request {
            generation: 21,
            query: Query::new(Route::OpenAlex(None), "botany"),
        };
        client.submit(browse).unwrap();
        client.cancel_arrivals();
        let result = client.completions.recv_timeout(API_TIMEOUT).unwrap();
        assert_eq!(result.generation, 21);
        assert_eq!(
            result.result.unwrap_err(),
            DiscoveryError::Failed(RATE_LIMIT.into())
        );
    }

    #[test]
    fn resume_uses_only_public_date_filters_and_a_numbered_page() {
        let mut request = request();
        request.start = PAGE_SIZE + 1;
        let url = request.url();
        let params: HashMap<_, _> = url.query_pairs().collect();

        assert_eq!(params["page"], "2");
        assert_eq!(params["sort"], "publication_date:desc");
        assert_eq!(
            params["filter"],
            concat!(
                "language:en,has_pdf_url:true,has_content.pdf:true,",
                "to_publication_date:2026-12-17,from_publication_date:2026-12-10,",
                "primary_topic.field.id:17"
            )
        );
        assert!(!params.contains_key("search"));
        assert!(!params.contains_key("api_key"));
    }

    #[test]
    fn overlap_reuses_exact_editions_and_resumes_without_metadata_or_publisher_requests() {
        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().to_owned());
        let shared = Rc::new(Shared::new(cache, reqwest::Client::new(), Quota::default()));
        let mut worker = Worker::new(shared.clone());
        let mut request = request();
        request.start = 1;

        let url = "https://example.org/paper.pdf";
        let bytes = include_bytes!("../../tests/fixtures/pixel-smoke.pdf");
        let digest = blake3::hash(bytes).to_hex();
        let mut results = Vec::new();
        for key in ["W1", "W1", "W1", "W2", "W2", "W3", "W4", "W5", "W6", "W7"] {
            results.push(json!({
                "id": format!("https://openalex.org/{key}"),
                "language": "en",
                "publication_date": "2026-12-10",
                "has_content": {"pdf": true},
                "locations": [{"is_oa": true, "pdf_url": url}]
            }));

            let id = PaperId::openalex(key, &digest).unwrap();
            std::fs::write(shared.cache.cached_path(&id).unwrap(), bytes).unwrap();
            *shared.edition(key).blocking_lock() = Some((id, url.parse().unwrap()));
        }

        results.last_mut().unwrap()["publication_date"] = json!("2026-12-18");
        let page = serde_json::from_value(json!({
            "meta": {"count": results.len()},
            "results": results
        }))
        .unwrap();
        worker.pages.put(request.url(), page);

        // No I/O or timer driver. Any attempted transfer fails this test.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let batch = runtime.block_on(worker.arrivals(request.clone())).unwrap();
        assert_eq!(batch.matched_known, ["W1"]);
        assert_eq!(batch.papers.len(), MAX_PARALLEL_PDFS);
        let works: HashSet<_> = batch
            .papers
            .iter()
            .map(|paper| paper.id.work_id())
            .collect();
        assert_eq!(works, HashSet::from(["W2", "W3", "W4", "W5"]));

        request.start = batch.next.unwrap();
        let last = runtime.block_on(worker.arrivals(request)).unwrap();
        assert_eq!(last.papers.len(), 1);
        assert_eq!(last.papers[0].id.work_id(), "W6");
        assert_eq!(last.next, None);
    }
}
