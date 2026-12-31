use super::super::{HfDownloadProgress, download_hf_file};
use super::*;
use crate::app_handle::AppHandle;
use hf_hub::Cache;
use hf_hub::api::tokio::{ApiBuilder, ApiError};
use sha2::{Digest, Sha256};
use std::fs;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn write_temp_file(data: &[u8]) -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("model.partial");
    let mut f = File::create(&path).unwrap();
    f.write_all(data).unwrap();
    (dir, path)
}

#[test]
fn test_verify_sha256_skipped_when_none() {
    let (_dir, path) = write_temp_file(b"anything");
    assert!(ModelManager::verify_sha256(&path, None, "custom").is_ok());
    assert!(
        path.exists(),
        "file must be untouched when verification is skipped"
    );
}

#[test]
fn test_verify_sha256_fails_when_file_missing() {
    let dir = TempDir::new().unwrap();
    let missing_path = dir.path().join("gone.partial");

    let result =
        ModelManager::verify_sha256(&missing_path, Some("anyexpectedhash"), "missing_model");

    assert!(result.is_err(), "missing file must return an error");
}

fn sha_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn http_response(status_line: &str, headers: &[String], body: &[u8]) -> Vec<u8> {
    let mut head = format!("HTTP/1.1 {}\r\nConnection: close\r\n", status_line);
    for h in headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

async fn read_request_head(sock: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if sock.read_exact(&mut byte).await.is_err() {
            break;
        }
        buf.push(byte[0]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn serve_once(response: Vec<u8>) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let head = read_request_head(&mut sock).await;
        let _ = sock.write_all(&response).await;
        let _ = sock.shutdown().await;
        head.to_lowercase()
    });
    (format!("http://{}/file", addr), handle)
}

async fn run_download(
    url: &str,
    partial: &Path,
    expected_size: Option<u64>,
    expected_sha256: Option<&str>,
    cancel: &CancellationToken,
) -> Result<HttpDownloadOutcome> {
    ModelManager::download_http_resumable_with_events(
        "test/model",
        url,
        partial,
        expected_size,
        expected_sha256,
        cancel,
        &|_| {},
    )
    .await
}

#[tokio::test]
async fn http_fresh_download_completes_and_verifies() {
    let body = b"hello world";
    let (url, server) = serve_once(http_response(
        "200 OK",
        &[format!("Content-Length: {}", body.len())],
        body,
    ))
    .await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");

    let out = run_download(
        &url,
        &partial,
        Some(body.len() as u64),
        Some(&sha_hex(body)),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(matches!(out, HttpDownloadOutcome::Completed));
    assert_eq!(fs::read(&partial).unwrap(), body);
    let head = server.await.unwrap();
    assert!(
        !head.contains("range:"),
        "fresh download must not send a Range header"
    );
}

#[tokio::test]
async fn http_resume_appends_with_valid_content_range() {
    let full = b"helloworld";
    let (url, server) = serve_once(http_response(
        "206 Partial Content",
        &[
            "Content-Range: bytes 5-9/10".to_string(),
            "Content-Length: 5".to_string(),
        ],
        &full[5..],
    ))
    .await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");
    fs::write(&partial, &full[..5]).unwrap();

    let out = run_download(
        &url,
        &partial,
        Some(10),
        Some(&sha_hex(full)),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(matches!(out, HttpDownloadOutcome::Completed));
    assert_eq!(fs::read(&partial).unwrap(), full);
    let head = server.await.unwrap();
    assert!(head.contains("range: bytes=5-"), "got request: {head}");
}

#[tokio::test]
async fn http_wrong_content_range_discards_partial() {
    let full = b"helloworld";
    let (url, _server) = serve_once(http_response(
        "206 Partial Content",
        &[
            "Content-Range: bytes 0-9/10".to_string(),
            "Content-Length: 10".to_string(),
        ],
        full,
    ))
    .await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");
    fs::write(&partial, &full[..5]).unwrap();

    let err = run_download(
        &url,
        &partial,
        Some(10),
        Some(&sha_hex(full)),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();

    assert!(err.to_string().contains("Content-Range"), "{err}");
    assert!(!partial.exists(), "corrupt-prone partial must be deleted");
}

#[tokio::test]
async fn http_range_ignored_200_restarts_from_zero() {
    let body = b"helloworld!";
    let (url, _server) = serve_once(http_response(
        "200 OK",
        &[format!("Content-Length: {}", body.len())],
        body,
    ))
    .await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");
    fs::write(&partial, b"XXXXX").unwrap();

    let out = run_download(
        &url,
        &partial,
        Some(body.len() as u64),
        Some(&sha_hex(body)),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(matches!(out, HttpDownloadOutcome::Completed));
    assert_eq!(fs::read(&partial).unwrap(), body);
}

#[tokio::test]
async fn http_416_with_hash_finalizes_complete_partial() {
    let body = b"the whole file";
    let (url, _server) = serve_once(http_response("416 Range Not Satisfiable", &[], b"")).await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");
    fs::write(&partial, body).unwrap();

    let out = run_download(
        &url,
        &partial,
        None,
        Some(&sha_hex(body)),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(matches!(out, HttpDownloadOutcome::Completed));
    assert_eq!(fs::read(&partial).unwrap(), body);
}

#[tokio::test]
async fn http_416_with_wrong_hash_clears_partial() {
    let (url, _server) = serve_once(http_response("416 Range Not Satisfiable", &[], b"")).await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");
    fs::write(&partial, b"corrupted bytes").unwrap();

    let err = run_download(
        &url,
        &partial,
        None,
        Some(&sha_hex(b"the real file")),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();

    assert!(err.to_string().contains("corrupt"), "{err}");
    assert!(
        !partial.exists(),
        "failed verification must delete the partial"
    );
}

#[tokio::test]
async fn http_416_clears_a_partial_it_cannot_verify() {
    let sha = sha_hex(b"1234567890");
    let short = (b"12345".as_slice(), Some(10), Some(sha.as_str()));
    let nothing_to_check_against = (b"whatever".as_slice(), None, None);
    for (on_disk, expected_size, expected_sha) in [short, nothing_to_check_against] {
        let (url, _server) = serve_once(http_response("416 Range Not Satisfiable", &[], b"")).await;
        let dir = TempDir::new().unwrap();
        let partial = dir.path().join("m.partial");
        fs::write(&partial, on_disk).unwrap();

        let err = run_download(
            &url,
            &partial,
            expected_size,
            expected_sha,
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();

        assert!(err.to_string().contains("416"), "{err}");
        assert!(!partial.exists());
    }
}

#[tokio::test]
async fn http_full_size_partial_verified_without_network() {
    let body = b"complete content";
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");
    fs::write(&partial, body).unwrap();

    let out = run_download(
        "http://127.0.0.1:9/unreachable",
        &partial,
        Some(body.len() as u64),
        Some(&sha_hex(body)),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(matches!(out, HttpDownloadOutcome::Completed));
    assert_eq!(fs::read(&partial).unwrap(), body);
}

#[tokio::test]
async fn http_oversized_partial_restarts_clean() {
    let body = b"12345";
    let (url, server) = serve_once(http_response(
        "200 OK",
        &[format!("Content-Length: {}", body.len())],
        body,
    ))
    .await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");
    fs::write(&partial, b"garbage-beyond-expected").unwrap();

    let out = run_download(
        &url,
        &partial,
        Some(body.len() as u64),
        Some(&sha_hex(body)),
        &CancellationToken::new(),
    )
    .await
    .unwrap();

    assert!(matches!(out, HttpDownloadOutcome::Completed));
    assert_eq!(fs::read(&partial).unwrap(), body);
    let head = server.await.unwrap();
    assert!(
        !head.contains("range:"),
        "oversized partial must restart, not resume: {head}"
    );
}

#[tokio::test]
async fn http_conflicting_content_length_rejected_before_writing() {
    let (url, _server) = serve_once(http_response(
        "200 OK",
        &["Content-Length: 10".to_string()],
        b"0123456789",
    ))
    .await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");

    let err = run_download(
        &url,
        &partial,
        Some(5),
        Some(&sha_hex(b"01234")),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();

    assert!(err.to_string().contains("advertises"), "{err}");
    assert!(
        !partial.exists(),
        "nothing may be written on an up-front size conflict"
    );
}

#[tokio::test]
async fn http_body_exceeding_expected_size_aborts_and_clears() {
    let (url, _server) = serve_once(http_response(
        "200 OK",
        &["Transfer-Encoding: chunked".to_string()],
        b"3\r\nabc\r\n5\r\ndefgh\r\n0\r\n\r\n",
    ))
    .await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");

    let err = run_download(
        &url,
        &partial,
        Some(5),
        Some(&sha_hex(b"abcde")),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();

    assert!(err.to_string().contains("more than"), "{err}");
    assert!(!partial.exists(), "tainted partial must be deleted");
}

#[tokio::test]
async fn http_wrong_hash_after_download_clears_partial() {
    let body = b"tampered bytes";
    let (url, _server) = serve_once(http_response(
        "200 OK",
        &[format!("Content-Length: {}", body.len())],
        body,
    ))
    .await;
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");

    let err = run_download(
        &url,
        &partial,
        Some(body.len() as u64),
        Some(&sha_hex(b"the expected bytes")),
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();

    assert!(err.to_string().contains("corrupt"), "{err}");
    assert!(!partial.exists());
}

#[tokio::test]
async fn http_cancel_while_awaiting_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _ = read_request_head(&mut sock).await;
        tokio::time::sleep(Duration::from_secs(600)).await;
    });
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");

    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        trigger.cancel();
    });

    let started = Instant::now();
    let out = run_download(
        &format!("http://{}/file", addr),
        &partial,
        Some(10),
        Some("00"),
        &cancel,
    )
    .await
    .unwrap();

    assert!(matches!(out, HttpDownloadOutcome::Cancelled));
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "cancel must not wait out the stall timeout"
    );
}

#[tokio::test]
async fn http_cancel_during_stalled_body_keeps_partial() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _ = read_request_head(&mut sock).await;
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nabc")
            .await;
        tokio::time::sleep(Duration::from_secs(600)).await;
    });
    let dir = TempDir::new().unwrap();
    let partial = dir.path().join("m.partial");

    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let received = partial.clone();
    tokio::spawn(async move {
        // Cancel once the download has written what the server sent before it stalled.
        while fs::metadata(&received).map_or(0, |file| file.len()) < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        trigger.cancel();
    });

    let out = run_download(
        &format!("http://{}/file", addr),
        &partial,
        Some(100),
        Some("00"),
        &cancel,
    )
    .await
    .unwrap();

    assert!(matches!(out, HttpDownloadOutcome::Cancelled));
    assert_eq!(
        fs::read(&partial).unwrap(),
        b"abc",
        "bytes received before the cancel must be kept for resume"
    );
}

const HF_CHUNK: usize = 1_000;
const HF_SIZE: usize = 100 * HF_CHUNK + 7;

fn hf_body() -> Vec<u8> {
    (0..HF_SIZE as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
}

/// A Hugging Face endpoint with one file, and a cache to download it to.
struct HfServer {
    endpoint: String,
    cache: TempDir,
    /// Where each chunk request started, in the order they arrived.
    starts: Arc<Mutex<Vec<usize>>>,
    /// How many chunk requests to answer before dropping every new one.
    answers: Arc<AtomicUsize>,
    ignore_range: Arc<AtomicBool>,
}

impl HfServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
            cache: TempDir::new().unwrap(),
            starts: Arc::default(),
            answers: Arc::new(AtomicUsize::new(usize::MAX)),
            ignore_range: Arc::default(),
        };
        let (starts, answers) = (server.starts.clone(), server.answers.clone());
        let ignore_range = server.ignore_range.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let (starts, answers) = (starts.clone(), answers.clone());
                let ignore_range = ignore_range.clone();
                tokio::spawn(async move {
                    let head = read_request_head(&mut sock).await.to_lowercase();
                    let Some(range) = head.split("range: bytes=").nth(1) else {
                        return;
                    };
                    let (from, to) = range.lines().next().unwrap().split_once('-').unwrap();
                    let from: usize = from.parse().unwrap();
                    let to = HF_SIZE.min(to.trim().parse::<usize>().unwrap() + 1);
                    // hf-hub asks for the first byte alone to read the headers.
                    if to > 1 {
                        let asked = {
                            let mut starts = starts.lock().unwrap();
                            starts.push(from);
                            starts.len()
                        };
                        if asked > answers.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                    let (status, body) = if ignore_range.load(Ordering::SeqCst) && to > 1 {
                        ("200 OK", hf_body())
                    } else {
                        ("206 Partial Content", hf_body()[from..to].to_vec())
                    };
                    let headers = [
                        "ETag: \"etag\"".to_string(),
                        "X-Repo-Commit: commit".to_string(),
                        format!("X-Linked-Size: {HF_SIZE}"),
                        format!("Content-Length: {}", body.len()),
                    ];
                    let _ = sock
                        .write_all(&http_response(status, &headers, &body))
                        .await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        server
    }

    async fn attempt(
        &self,
        streams: usize,
        progress: &HfDownloadProgress,
    ) -> Result<std::path::PathBuf, ApiError> {
        let repo = ApiBuilder::from_cache(Cache::new(self.cache.path().to_path_buf()))
            .with_endpoint(self.endpoint.clone())
            .with_chunk_size(Some(HF_CHUNK))
            .with_max_files(streams)
            .build()
            .unwrap()
            .model("org/model".into());
        let token = CancellationToken::new();
        progress.start_attempt(token.clone());
        download_hf_file(repo, "model.gguf".into(), progress.clone(), token).await
    }

    fn blob(&self, name: &str) -> std::path::PathBuf {
        self.cache
            .path()
            .join("models--org--model/blobs")
            .join(name)
    }
}

fn hf_progress() -> (HfDownloadProgress, Arc<Mutex<Vec<DownloadProgress>>>) {
    let app = AppHandle::detached();
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    app.listen("model-download-progress", move |event| {
        let progress = serde_json::from_value(event.payload.clone()).unwrap();
        seen.lock().unwrap().push(progress);
    });
    (HfDownloadProgress::new(app, "org/model".into()), events)
}

/// Fails if the chunks start out of file order again, as they do on a multi-threaded runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hf_download_keeps_what_it_had_when_the_connection_drops() {
    let server = HfServer::start().await;
    let (progress, events) = hf_progress();

    // One stream makes the order exact. The scheduler shuffles one stream as much as four.
    server.answers.store(60, Ordering::SeqCst);
    assert!(server.attempt(1, &progress).await.is_err());
    server.answers.store(usize::MAX, Ordering::SeqCst);
    let first_attempt = std::mem::take(&mut *server.starts.lock().unwrap());
    let in_order: Vec<usize> = (0..=60).map(|chunk| chunk * HF_CHUNK).collect();
    assert_eq!(first_attempt, in_order);

    let path = server.attempt(4, &progress).await.unwrap();
    assert_eq!(fs::read(&path).unwrap(), hf_body());
    let resumed_at = server.starts.lock().unwrap().iter().min().copied();
    assert_eq!(resumed_at, Some(60 * HF_CHUNK));

    let events = events.lock().unwrap();
    assert!(events.is_sorted_by_key(|e| e.downloaded), "{events:?}");
    assert!(events.iter().all(|e| e.percentage <= 100.0));
    assert_eq!(events.last().unwrap().downloaded, HF_SIZE as u64);
}

/// Earlier versions left files like these. The last eight bytes say how much of the file is good.
#[tokio::test]
async fn hf_download_trusts_a_partial_file_up_to_its_marker() {
    for (marker, extra, resumes_at) in [
        (30 * HF_CHUNK, 0, 30 * HF_CHUNK),
        (0, 0, 0),
        (30 * HF_CHUNK, 5, 0), // Not the length hf-hub leaves, so nothing in it counts.
    ] {
        let server = HfServer::start().await;
        let mut partial = hf_body();
        let good = if extra == 0 { marker } else { 0 };
        partial[good..].fill(0xAA);
        partial.extend((marker as u64).to_le_bytes());
        partial.extend(vec![0xAA; extra]);
        fs::create_dir_all(server.blob("")).unwrap();
        fs::write(server.blob("etag.sync.part"), partial).unwrap();

        let path = server.attempt(4, &hf_progress().0).await.unwrap();
        assert_eq!(fs::read(&path).unwrap(), hf_body());
        assert_eq!(
            fs::canonicalize(&path).unwrap(),
            fs::canonicalize(server.blob("etag")).unwrap()
        );
        assert_eq!(
            server.starts.lock().unwrap().iter().min(),
            Some(&resumes_at)
        );
    }
}

#[tokio::test]
async fn hf_download_refuses_a_server_that_ignores_range() {
    let server = HfServer::start().await;
    let (progress, _) = hf_progress();

    server.answers.store(30, Ordering::SeqCst);
    assert!(server.attempt(4, &progress).await.is_err());
    server.answers.store(usize::MAX, Ordering::SeqCst);
    server.ignore_range.store(true, Ordering::SeqCst);
    assert!(matches!(
        server.attempt(4, &progress).await,
        Err(ApiError::Cancelled)
    ));
    assert!(progress.ignores_range());
    assert!(!server.blob("etag").exists());

    server.ignore_range.store(false, Ordering::SeqCst);
    let path = server.attempt(4, &progress).await.unwrap();
    assert!(!progress.ignores_range());
    assert_eq!(fs::read(&path).unwrap(), hf_body());
}
