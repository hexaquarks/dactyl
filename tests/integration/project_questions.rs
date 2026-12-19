use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use didakt::library::{Library, ReadingPosition};
use didakt::paper::{Paper, PaperId};
use didakt::paper_source::PaperSource;
use didakt::pdf::PdfCache;
use didakt::project_questions::{ProjectQuestion, QuestionState};
use tempfile::tempdir;
use time::{Duration as TimeDuration, OffsetDateTime};

const PDF: &[u8] = include_bytes!("../fixtures/physical-pages.pdf");
const V1_PDF_PATH: &str = "/pdf/2501.01234v1";
const V2_PDF_PATH: &str = "/pdf/2501.01234v2";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const FIXTURE_POLL_INTERVAL: Duration = Duration::from_millis(10);
const CREATED: OffsetDateTime = OffsetDateTime::UNIX_EPOCH;
const UPDATED: OffsetDateTime = CREATED.checked_add(TimeDuration::minutes(5)).unwrap();
const INFERENCE_QUESTION: &str = "Did both studies use the same inference budget?";

#[test]
fn retained_legacy_source_opens_after_library_unlink_with_a_newer_edition_present() {
    let profile = tempdir().unwrap();
    let library = Library::new(profile.path().join("library"));
    let pdf_dir = profile.path().join("pdf");
    fs::create_dir(&pdf_dir).unwrap();

    let original = paper("astro-ph/9901234", 1);
    let mut revision = paper("astro-ph/9901234", 2);
    revision.title = "Revised experiment".into();

    fs::write(pdf_dir.join("astro-ph_9901234v1.pdf"), PDF).unwrap();
    fs::write(pdf_dir.join("astro-ph_9901234v2.pdf"), PDF).unwrap();
    library
        .save(original.clone(), ReadingPosition::default())
        .unwrap();
    library
        .save(revision.clone(), ReadingPosition::default())
        .unwrap();

    let source = source(&original, 3);
    let saved_source = serde_json::to_vec(&source).unwrap();
    library.remove(&original.id).unwrap();

    let restored: PaperSource = serde_json::from_slice(&saved_source).unwrap();
    let document = restored.open(&PdfCache::new(pdf_dir)).unwrap();

    assert_eq!(restored.paper(), &original);
    assert_eq!(restored.page_in(&document).unwrap().get(), 3);
    assert!(document.path().ends_with("astro-ph_9901234v1.pdf"));
    assert!(document.pages()[2].starts_with("The third physical page"));
    assert_eq!(library.load().unwrap().entries()[0].paper.id, revision.id);
}

#[test]
fn source_prepares_an_exact_download_url_even_when_metadata_points_elsewhere() {
    let mut original = paper("astro-ph/9901234", 1);
    original.pdf_url = "http://export.arxiv.org/pdf/astro-ph/9901234v8?download=1#here".into();
    let pinned = source(&original, 2).opening_paper();
    assert_eq!(
        pinned.pdf_url,
        "https://export.arxiv.org/pdf/astro-ph/9901234v1"
    );

    original.pdf_url = "http://127.0.0.1:1234/pdf/astro-ph/9901234v8".into();
    let pinned = source(&original, 2).opening_paper();
    assert_eq!(pinned.pdf_url, "https://arxiv.org/pdf/astro-ph/9901234v1");
}

#[test]
fn a_cache_miss_requests_the_exact_edition_and_keeps_a_blank_physical_page() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();

    let profile = tempdir().unwrap();
    let pdf_dir = profile.path().join("pdf");
    let mut original = paper("2501.01234", 1);
    original.pdf_url = format!("http://{address}{V1_PDF_PATH}");

    let request = thread::spawn(move || {
        let mut connection = accept_request(&listener, V1_PDF_PATH);
        send_pdf(&mut connection);
    });

    let source = source(&original, 2);
    let document = source.open(&PdfCache::new(pdf_dir)).unwrap();

    request.join().unwrap();
    assert!(document.path().ends_with("2501.01234v1.pdf"));
    assert_eq!(source.page_in(&document).unwrap().get(), 2);
    assert!(document.pages()[1].is_empty());
}

#[test]
fn a_redirect_to_another_edition_cannot_open_or_fill_the_pinned_cache() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (finished, is_finished) = mpsc::channel();

    let server = thread::spawn(move || {
        let mut connection = accept_request(&listener, V1_PDF_PATH);
        write!(
            connection,
            "HTTP/1.1 302 Found\r\nLocation: {V2_PDF_PATH}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        drop(connection);

        loop {
            match listener.accept() {
                Ok((mut connection, _)) => {
                    connection.set_nonblocking(false).unwrap();
                    assert_request(&connection, V2_PDF_PATH);
                    send_pdf(&mut connection);
                    return true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let result = is_finished.recv_timeout(FIXTURE_POLL_INTERVAL);
                    if result != Err(mpsc::RecvTimeoutError::Timeout) {
                        return false;
                    }
                }
                Err(error) => panic!("Could not accept fixture request: {error}"),
            }
        }
    });

    let profile = tempdir().unwrap();
    let pdf_dir = profile.path().join("pdf");
    let mut original = paper("2501.01234", 1);
    original.pdf_url = format!("http://{address}{V1_PDF_PATH}");

    let source = source(&original, 3);
    let result = source.open(&PdfCache::new(pdf_dir.clone()));
    let _ = finished.send(());
    let requested_revision = server.join().unwrap();

    let error = result.unwrap_err();
    assert!(error.to_string().contains("2501.01234v1"));
    assert!(!requested_revision);
    assert!(!pdf_dir.join("2501.01234v1.pdf").exists());
}

#[test]
fn invalid_physical_page_is_an_error_with_pinned_source_context() {
    let profile = tempdir().unwrap();
    let pdf_dir = profile.path().join("pdf");
    fs::create_dir(&pdf_dir).unwrap();

    let original = paper("2501.01234", 1);
    fs::write(pdf_dir.join("2501.01234v1.pdf"), PDF).unwrap();
    let source = source(&original, 4);

    let error = source.open(&PdfCache::new(pdf_dir)).unwrap_err();
    assert!(error.to_string().contains(&original.title));
    assert!(error.to_string().contains("2501.01234v1"));
    assert!(error.to_string().contains("page 4"));
}

#[test]
fn source_unavailability_names_the_snapshot_and_allows_an_exact_cache_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);

    let profile = tempdir().unwrap();
    let pdf_dir = profile.path().join("pdf");
    let mut original = paper("2501.01234", 1);
    original.pdf_url = format!("http://{address}/pdf/2501.01234v1");
    let source = source(&original, 3);
    let cache = PdfCache::new(pdf_dir.clone());

    let error = source.open(&cache).unwrap_err();
    assert!(error.to_string().contains(&original.title));
    assert!(error.to_string().contains("2501.01234v1"));
    assert!(error.to_string().contains("page 3"));

    fs::write(pdf_dir.join("2501.01234v1.pdf"), PDF).unwrap();
    assert!(source.open(&cache).is_ok());
}

#[test]
fn duplicate_attachments_after_reload_preserve_snapshot_order_and_timestamp() {
    let original = paper("2501.01234", 1);
    let mut question =
        ProjectQuestion::new(INFERENCE_QUESTION, Some(source(&original, 1)), CREATED).unwrap();
    let evidence = paper("astro-ph/9901234", 1);
    let first = source(&evidence, 3);
    let next_page = source(&evidence, 1);
    let next_edition = source(&paper("astro-ph/9901234", 2), 3);

    assert!(question.attach_evidence(first.clone(), CREATED));
    assert!(question.attach_evidence(next_page.clone(), CREATED));
    assert!(question.attach_evidence(next_edition.clone(), CREATED));

    let saved = serde_json::to_vec(&question).unwrap();
    let mut restored: ProjectQuestion = serde_json::from_slice(&saved).unwrap();
    let mut new_metadata = evidence;
    new_metadata.title = "Refreshed metadata".into();

    assert!(!restored.attach_evidence(source(&new_metadata, 3), UPDATED));
    assert_eq!(restored.id(), question.id());
    assert_eq!(restored.evidence(), &[first, next_page, next_edition]);
    assert_eq!(restored.origin().unwrap().paper(), &original);
    assert_eq!(restored.updated_at(), CREATED);
    assert_eq!(serde_json::to_vec(&restored).unwrap(), saved);
}

#[test]
fn authored_question_supports_edit_resolution_reopen_and_blank_answers() {
    assert!(ProjectQuestion::new(" \n ", None, CREATED).is_err());

    let mut question = ProjectQuestion::new("q, ?, s\nSecond line", None, CREATED).unwrap();
    assert_eq!(question.text(), "q, ?, s\nSecond line");
    assert_eq!(question.state(), QuestionState::Open);
    assert!(question.origin().is_none());
    assert!(question.edit_question("\n", UPDATED).is_err());
    assert_eq!(question.updated_at(), CREATED);
    assert!(question.edit_question(INFERENCE_QUESTION, UPDATED).unwrap());
    assert_eq!(question.text(), INFERENCE_QUESTION);

    assert!(question.resolve(" \n ", UPDATED));
    assert_eq!(question.state(), QuestionState::Resolved);
    assert!(question.answer().is_none());
    assert!(!question.resolve("A second submission", UPDATED));
    assert!(question.edit_answer("Both used 100 samples.\nSee the appendix.", UPDATED));
    assert!(question.reopen(UPDATED));
    assert_eq!(question.state(), QuestionState::Open);
    assert_eq!(
        question.answer(),
        Some("Both used 100 samples.\nSee the appendix.")
    );

    let saved = serde_json::to_vec(&question).unwrap();
    let mut restored: ProjectQuestion = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored, question);
    assert_eq!(restored.created_at(), CREATED);
    assert_eq!(restored.updated_at(), UPDATED);
    assert!(restored.resolve("Comparison confirmed.", UPDATED));
    assert_eq!(restored.answer(), Some("Comparison confirmed."));
    assert!(restored.edit_answer(" ", UPDATED));
    assert!(restored.answer().is_none());
}

#[test]
fn zero_is_rejected_when_loading_a_source() {
    let source = source(&paper("2501.01234", 1), 1);
    let mut value = serde_json::to_value(source).unwrap();
    value["page"] = serde_json::json!(0);

    assert!(serde_json::from_value::<PaperSource>(value).is_err());
}

fn paper(arxiv_id: &str, version: u32) -> Paper {
    let id = PaperId::new(arxiv_id, NonZeroU32::new(version).unwrap());

    Paper {
        pdf_url: format!("https://arxiv.org/pdf/{id}"),
        title: "Inference budget measurements".into(),
        authors: vec!["Fixture Author".into()],
        summary: "Representative source metadata".into(),
        categories: vec!["cs.AI".into()],
        published_at: Some(CREATED),
        id,
    }
}

fn source(paper: &Paper, page: usize) -> PaperSource {
    PaperSource::new(paper.clone(), NonZeroUsize::new(page).unwrap())
}

fn accept_request(listener: &TcpListener, expected_path: &str) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let connection = loop {
        match listener.accept() {
            Ok((connection, _)) => break connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "No PDF request arrived");
                thread::sleep(FIXTURE_POLL_INTERVAL);
            }
            Err(error) => panic!("Could not accept fixture request: {error}"),
        }
    };

    connection.set_nonblocking(false).unwrap();
    assert_request(&connection, expected_path);
    connection
}

fn assert_request(connection: &TcpStream, path: &str) {
    connection.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
    let mut headers = BufReader::new(connection).lines();
    assert_eq!(
        headers.next().unwrap().unwrap(),
        format!("GET {path} HTTP/1.1")
    );

    for header in headers {
        if header.unwrap().is_empty() {
            break;
        }
    }
}

fn send_pdf(connection: &mut TcpStream) {
    write!(
        connection,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        PDF.len()
    )
    .unwrap();
    connection.write_all(PDF).unwrap();
}
