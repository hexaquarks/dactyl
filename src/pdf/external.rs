// Location URLs come from publishers and repositories. Check each redirect before
// connecting and pin the approved addresses so a second DNS lookup cannot change them.
use std::{
    fs,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use reqwest::{Client, Url, header::LOCATION, redirect::Policy, retry};
use tempfile::NamedTempFile;

use super::{
    PDF_USER_AGENT, PdfCache, PreviewPdf, page_bounds_script, parse_page_dimensions, pdf_digest,
};
use crate::paper::PaperId;

const MAX_DISCOVERY_PAGES: usize = 1_000;
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REDIRECTS: usize = 3;
const HTTPS_PORT: u16 = 443;
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PDF_BYTES: usize = 32 * 1024 * 1024;
const PDF_HEADER: &[u8] = b"%PDF-";

pub(crate) fn external_url(source: &str) -> Option<Url> {
    let mut url = Url::parse(source).ok()?;
    let domain = url.domain()?.trim_end_matches('.');
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !domain.contains('.')
        || domain == "openalex.org"
        || domain.ends_with(".openalex.org")
        || domain.ends_with(".local")
        || url
            .query_pairs()
            .any(|(key, _)| key.eq_ignore_ascii_case("api_key"))
    {
        return None;
    }

    url.set_fragment(None);
    Some(url)
}

fn public_address(ip: Ipv4Addr) -> bool {
    // Exclude IANA special-use blocks without stable std predicates, including
    // shared carrier space, benchmarking, protocol assignments and reserved space.
    let special = matches!(
        ip.octets(),
        [0 | 240..=255, ..]
            | [100, 64..=127, ..]
            | [198, 18..=19, ..]
            | [192, 0, 0, _]
            | [192, 88, 99, _]
    );

    !special
        && !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_multicast()
        && !ip.is_documentation()
}

fn unavailable() -> io::Error {
    io::Error::other("No accessible external PDF")
}

async fn request(url: Url) -> io::Result<reqwest::Response> {
    let domain = url.domain().ok_or_else(unavailable)?;
    let addresses = tokio::net::lookup_host((domain, HTTPS_PORT))
        .await?
        .filter(|address| matches!(address.ip(), IpAddr::V4(ip) if public_address(ip)))
        .collect::<Vec<_>>();
    if addresses.is_empty() {
        return Err(unavailable());
    }

    let client = Client::builder()
        .user_agent(PDF_USER_AGENT)
        .no_proxy()
        .redirect(Policy::none())
        .retry(retry::never())
        .resolve_to_addrs(domain, &addresses)
        .build()
        .map_err(|_| unavailable())?;

    client.get(url).send().await.map_err(|_| unavailable())
}

async fn fetch(source: &str, file: &mut NamedTempFile) -> io::Result<()> {
    let mut url = external_url(source).ok_or_else(unavailable)?;
    for _ in 0..=MAX_REDIRECTS {
        let mut response = request(url).await?;
        if response.status().is_redirection() {
            let target = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|path| response.url().join(path).ok())
                .ok_or_else(unavailable)?;
            url = external_url(target.as_str()).ok_or_else(unavailable)?;
            continue;
        }

        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|size| size > MAX_PDF_BYTES as u64)
        {
            return Err(unavailable());
        }

        let mut received = 0;
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if chunk.len() > MAX_PDF_BYTES - received {
                return Err(unavailable());
            }

            // Many nominal PDFs are HTML consent pages with a successful status.
            if received < PDF_HEADER.len() {
                let expected = &PDF_HEADER[received..];
                let length = chunk.len().min(expected.len());
                if chunk[..length] != expected[..length] {
                    return Err(unavailable());
                }
            }

            file.write_all(&chunk)?;
            received += chunk.len();
        }

        return Ok(());
    }

    Err(unavailable())
}

impl PdfCache {
    pub(crate) async fn stage_external(&self, source: &str) -> io::Result<NamedTempFile> {
        fs::create_dir_all(self.directory())?;
        let mut staged = NamedTempFile::new_in(self.directory())?;
        tokio::time::timeout(TRANSFER_TIMEOUT, fetch(source, &mut staged)).await??;

        Ok(staged)
    }

    pub(crate) async fn accept_external(
        &self,
        work: &str,
        staged: NamedTempFile,
    ) -> io::Result<PaperId> {
        // A superseded subject drops this future. Stop MuPDF along with the
        // transfer so one damaged document cannot hold up the next subject.
        let script = page_bounds_script()?;
        let child = tokio::process::Command::new("mutool")
            .kill_on_drop(true)
            .arg("run")
            .arg(script.path())
            .arg(staged.path())
            .arg(MAX_DISCOVERY_PAGES.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;

        let output = tokio::time::timeout(VALIDATION_TIMEOUT, child.wait_with_output()).await??;
        parse_page_dimensions(output)?;

        let digest = pdf_digest(staged.path())?;
        let id = PaperId::openalex(work, &digest).ok_or_else(unavailable)?;

        let preview = PreviewPdf::Staged(Arc::new(staged.into_temp_path()));
        self.keep_preview(id.clone(), preview);
        Ok(id)
    }
}

pub(crate) fn check_edition(id: &PaperId, path: &std::path::Path) -> io::Result<()> {
    if let PaperId::OpenAlex {
        pdf_digest: expected,
        ..
    } = id
        && pdf_digest(path)? != *expected
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "This PDF differs from the recorded edition",
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_https_locations_can_supply_a_copy() {
        for url in [
            "http://example.org/file",
            "https://content.openalex.org/works/W123.pdf",
            "https://user@example.org/file",
            "https://host.local/file",
            "https://localhost/file",
            "https://example.org:8443/file",
            "https://example.org/file?api_key=redacted",
            "https://127.0.0.1/file",
            "https://[::1]/file",
        ] {
            assert!(external_url(url).is_none(), "{url}");
        }

        for address in [
            "127.0.0.1",
            "10.1.2.3",
            "169.254.169.254",
            "100.64.1.1",
            "192.168.0.1",
        ] {
            assert!(!public_address(address.parse().unwrap()));
        }
        assert!(external_url("https://arxiv.org/pdf/2501.12345").is_some());
    }

    #[test]
    fn a_validated_copy_opens_offline_and_cannot_be_replaced_with_another_edition() {
        let directory = tempfile::tempdir().unwrap();
        let cache = PdfCache::new(directory.path().to_owned());
        let mut staged = NamedTempFile::new_in(directory.path()).unwrap();
        staged
            .write_all(include_bytes!("../../tests/fixtures/physical-pages.pdf"))
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let id = runtime
            .block_on(cache.accept_external("W123", staged))
            .unwrap();

        cache.open(&id, "").unwrap();
        let path = cache.cached_path(&id).unwrap();
        fs::write(
            path,
            include_bytes!("../../tests/fixtures/raster-retention.pdf"),
        )
        .unwrap();
        assert!(cache.open(&id, "").is_err());
    }
}
