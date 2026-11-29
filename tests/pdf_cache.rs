use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::num::NonZeroU32;
use std::thread::{self, JoinHandle};

use dactyl::paper::PaperId;
use dactyl::pdf::PdfCache;
use tempfile::tempdir;

const PDF: &[u8] = include_bytes!("fixtures/physical-pages.pdf");

#[test]
fn preserves_empty_physical_pages_in_default_reading_order() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("astro-ph/9901234", NonZeroU32::MIN);
    let (url, server) = serve_pdf("200 OK", PDF);

    let document = cache.open(&id, &url).unwrap();

    assert_eq!(document.pages().len(), 3);
    assert!(document.pages()[0].starts_with("An original fixture"));
    assert!(document.pages()[0].contains("Reading-order body line 20."));
    assert!(document.pages()[1].is_empty());
    assert!(document.pages()[2].starts_with("The third physical page"));
    server.join().unwrap();
}

#[test]
fn cached_version_reopens_after_the_server_stops() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let first = PaperId::new("2501.01234", NonZeroU32::MIN);
    let second = PaperId::new("2501.01234", NonZeroU32::new(2).unwrap());
    let (url, server) = serve_pdf("200 OK", PDF);

    let opened = cache.open(&first, &url).unwrap();
    server.join().unwrap();

    let reopened = cache.open(&first, "offline").unwrap();
    assert_eq!(reopened, opened);
    assert_eq!(fs::read(reopened.path()).unwrap(), PDF);
    assert!(cache.open(&second, "offline").is_err());

    let (url, server) = serve_pdf("200 OK", PDF);
    let newer = cache.open(&second, &url).unwrap();
    server.join().unwrap();

    assert_ne!(newer.path(), reopened.path());
}

#[test]
fn failed_downloads_can_be_retried_without_a_partial_cache_entry() {
    let profile = tempdir().unwrap();
    let cache = PdfCache::new(profile.path().to_path_buf());
    let id = PaperId::new("2501.01234", NonZeroU32::MIN);
    let (url, server) = serve_pdf("503 Service Unavailable", b"Try again later");

    let error = cache.open(&id, &url).unwrap_err();
    server.join().unwrap();

    assert!(error.to_string().contains("503"));
    assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 0);

    let (url, server) = serve_pdf("200 OK", b"This response is not a PDF");
    let error = cache.open(&id, &url).unwrap_err();
    server.join().unwrap();

    assert!(error.to_string().contains("PDF"));
    assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 0);

    let (url, server) = serve_pdf("200 OK", PDF);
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

fn serve_pdf(status: &'static str, body: &'static [u8]) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/pdf/2501.01234v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut connection, _) = listener.accept().unwrap();
        let request = BufReader::new(&mut connection);
        for header in request.lines() {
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
