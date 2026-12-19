use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::num::NonZeroU32;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use didakt::paper::PaperId;
use didakt::pdf::PdfCache;
use tempfile::tempdir;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const FIXTURE_PDF_PATH: &str = "/pdf/2501.01234v1";
const PDF: &[u8] = include_bytes!("../fixtures/physical-pages.pdf");

#[test]
fn preserves_empty_physical_pages_in_default_reading_order() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("astro-ph/9901234", NonZeroU32::MIN);
    let (url, server) = serve_pdf(FIXTURE_PDF_PATH, "200 OK", PDF);

    let document = cache.open(&id, &url).unwrap();

    assert!(!document.path().with_extension("text.json").exists());
    assert_eq!(document.pages().len(), 3);
    assert!(document.pages()[0].starts_with("An original fixture"));
    assert!(document.pages()[0].contains("Reading-order body line 20."));
    assert!(document.pages()[1].is_empty());
    assert!(document.pages()[2].starts_with("The third physical page"));
    server.join().unwrap();
}

#[test]
fn reads_columns_in_order_and_preserves_wrapped_identifiers() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let columns = include_bytes!("../fixtures/reading-order.pdf");
    fs::write(profile.path().join(format!("{id}.pdf")), columns).unwrap();

    let document = cache.open(&id, "offline").unwrap();
    let [page] = document.pages() else {
        panic!("Expected one physical page");
    };

    // The PDF uses a ﬁ ligature and wraps both a word and a model name.
    let expected = concat!(
        "Left column: café and an efficient method. ",
        "We tested transduc- tion models [12]. ",
        "Compare ViT- L/16 with baseline. ",
        "Right column: García et al. [13]. ",
        "x + y = 7",
    );
    assert_eq!(
        page.split_whitespace().collect::<Vec<_>>().join(" "),
        expected
    );
}

#[test]
fn image_only_pages_keep_their_slots_without_inventing_evidence() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let images = include_bytes!("../fixtures/continuous-pages.pdf");
    fs::write(profile.path().join(format!("{id}.pdf")), images).unwrap();

    let document = cache.open(&id, "offline").unwrap();

    assert_eq!(document.pages(), ["", "", ""]);
}

#[test]
fn cached_version_reopens_after_the_server_stops() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let first = PaperId::new("2501.01234", NonZeroU32::MIN);
    let second = PaperId::new("2501.01234", NonZeroU32::new(2).unwrap());
    let (url, server) = serve_pdf(FIXTURE_PDF_PATH, "200 OK", PDF);

    let opened = cache.open(&first, &url).unwrap();
    server.join().unwrap();

    let reopened = cache.open(&first, "offline").unwrap();
    assert_eq!(reopened, opened);
    assert_eq!(fs::read(reopened.path()).unwrap(), PDF);
    assert!(cache.open(&second, "offline").is_err());

    let (url, server) = serve_pdf("/pdf/2501.01234v2", "200 OK", PDF);
    let newer = cache.open(&second, &url).unwrap();
    server.join().unwrap();

    assert_ne!(newer.path(), reopened.path());
}

#[test]
fn edition_qualified_downloads_discard_queries_before_requesting_the_pdf() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().join("pdf"));
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let (url, server) = serve_pdf(FIXTURE_PDF_PATH, "200 OK", PDF);

    let document = cache.open(&id, &format!("{url}?version=2")).unwrap();

    server.join().unwrap();
    assert_eq!(fs::read(document.path()).unwrap(), PDF);
}

#[test]
fn failed_downloads_can_be_retried_without_a_partial_cache_entry() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let (url, server) = serve_pdf(
        FIXTURE_PDF_PATH,
        "503 Service Unavailable",
        b"Try again later",
    );

    let error = cache.open(&id, &url).unwrap_err();
    server.join().unwrap();

    assert!(error.to_string().contains("503"));
    assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 0);

    let (url, server) = serve_pdf(FIXTURE_PDF_PATH, "200 OK", b"This response is not a PDF");
    let error = cache.open(&id, &url).unwrap_err();
    server.join().unwrap();

    assert!(error.to_string().contains("PDF"));
    assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 0);

    let (url, server) = serve_pdf(FIXTURE_PDF_PATH, "200 OK", PDF);
    assert!(cache.open(&id, &url).is_ok());
    server.join().unwrap();
}

#[test]
fn a_paper_id_cannot_escape_the_cache_directory() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().join("cache"));
    let outside = profile.path().join("outsidev1.pdf");
    fs::write(&outside, PDF).unwrap();
    let id = PaperId::new("../outside", NonZeroU32::MIN);

    assert!(cache.open(&id, "offline").is_err());
    assert_eq!(fs::read(&outside).unwrap(), PDF);
}

fn serve_pdf(
    path: &'static str,
    status: &'static str,
    body: &'static [u8],
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}{path}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let mut connection = loop {
            match listener.accept() {
                Ok((connection, _)) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "No PDF request arrived");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("Could not accept the PDF request: {error}"),
            }
        };
        connection.set_nonblocking(false).unwrap();
        connection.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
        let mut headers = BufReader::new(&mut connection).lines();
        assert_eq!(
            headers.next().unwrap().unwrap(),
            format!("GET {path} HTTP/1.1")
        );

        for header in headers {
            if header.unwrap().is_empty() {
                break;
            }
        }

        write!(
            connection,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len(),
        )
        .unwrap();
        connection.write_all(body).unwrap();
    });

    (url, server)
}

#[test]
fn reopening_an_unchanged_pdf_reuses_its_extracted_text() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let (url, server) = serve_pdf(FIXTURE_PDF_PATH, "200 OK", PDF);
    let opened = cache.open(&id, &url).unwrap();
    server.join().unwrap();

    assert_eq!(opened.pages().len(), 3);
    let sidecar = opened.path().with_extension("text.json");
    let past = std::time::SystemTime::UNIX_EPOCH;
    fs::File::open(&sidecar)
        .unwrap()
        .set_modified(past)
        .unwrap();

    let restarted = PdfCache::new(profile.path().to_path_buf());
    let reopened = restarted.open(&id, "offline").unwrap();

    assert_eq!(opened.pages(), reopened.pages());
    assert_eq!(fs::metadata(sidecar).unwrap().modified().unwrap(), past);
}

#[test]
fn a_changed_pdf_never_reuses_text_even_with_the_same_size_and_timestamp() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let (url, server) = serve_pdf(FIXTURE_PDF_PATH, "200 OK", PDF);
    let opened = cache.open(&id, &url).unwrap();
    server.join().unwrap();

    let modified = fs::metadata(opened.path()).unwrap().modified().unwrap();
    fs::write(opened.path(), vec![b'X'; PDF.len()]).unwrap();
    fs::File::open(opened.path())
        .unwrap()
        .set_modified(modified)
        .unwrap();

    let error = cache.open(&id, "offline").unwrap_err();
    assert!(error.to_string().contains("Could not open PDF"));
}

#[test]
fn a_damaged_text_cache_is_rebuilt_from_the_pdf_offline() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let (url, server) = serve_pdf(FIXTURE_PDF_PATH, "200 OK", PDF);
    let opened = cache.open(&id, &url).unwrap();
    server.join().unwrap();

    assert_eq!(opened.pages().len(), 3);
    let sidecar = opened.path().with_extension("text.json");
    fs::write(&sidecar, b"{damaged").unwrap();

    let reopened = cache.open(&id, "offline").unwrap();

    assert_eq!(opened.pages(), reopened.pages());
    assert!(serde_json::from_slice::<serde_json::Value>(&fs::read(sidecar).unwrap()).is_ok());
}
