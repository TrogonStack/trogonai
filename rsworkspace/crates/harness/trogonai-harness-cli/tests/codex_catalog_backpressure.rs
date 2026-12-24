//! Native body buffering must not turn a slow reader into a truncated catalog.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::StreamExt;
use serde_json::json;
use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_gateway::model_catalog::{CatalogRequest, CatalogSource, CatalogView};
use trogonai_harness_gateway::{CodexModelCatalog, CodexModelCatalogOverrides};
use trogonai_harness_host::{CancelToken, HttpError, HttpRequest, HttpResponse, HttpTransport, Timer, Tracer};
use trogonai_harness_host_native::{BlockingTimer, NativeHttpTransport};

const READER_PAUSE: Duration = Duration::from_millis(100);
const WAIT: Duration = Duration::from_secs(5);

fn server(body: Vec<u8>, content_length: Option<usize>) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/models", listener.local_addr().unwrap());
    let fixture = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        let mut request = Vec::new();
        let mut byte = [0; 1];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
            assert!(request.len() < 64 * 1024);
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            content_length.unwrap_or(body.len())
        )
        .unwrap();
        let _ = stream.write_all(&body);
    });
    (url, fixture)
}

#[test]
fn a_paused_native_body_reader_receives_every_byte_beyond_the_bounded_backlog() {
    let expected = vec![b'x'; 1024 * 1024];
    let (url, fixture) = server(expected.clone(), None);
    let response = block_on(NativeHttpTransport::new().send(HttpRequest::get(url))).unwrap();
    thread::sleep(READER_PAUSE);
    let actual = block_on(async {
        let mut body = response.body;
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        bytes
    });
    fixture.join().unwrap();
    assert_eq!(actual.len(), expected.len(), "backpressure must not become EOF");
    assert!(actual == expected);
}

struct PausedNativeTransport;

#[async_trait]
impl HttpTransport for PausedNativeTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let response = NativeHttpTransport::new().send(request).await?;
        BlockingTimer.sleep(READER_PAUSE).await;
        Ok(response)
    }
}

#[test]
fn a_codex_catalog_larger_than_the_native_backlog_remains_valid() {
    let body = serde_json::to_vec(&json!({"models":[{
        "slug":"gpt-5.6-luna", "visibility":"list", "supported_in_api":true,
        "context_window":272000, "input_modalities":["text","image"],
        "additional_speed_tiers":["fast"],
        "supported_reasoning_levels":[{"effort":"low"},{"effort":"ultra"}],
        "description":"x".repeat(610_000)
    }]}))
    .unwrap();
    let (url, fixture) = server(body, None);
    let cancel = CancelToken::new();
    let tracer = Tracer::disabled();
    let source = CodexModelCatalog::new(&PausedNativeTransport, &BlockingTimer, &cancel, None, 0, &tracer)
        .with_overrides(CodexModelCatalogOverrides {
            models_url: Some(&url),
            client_version: None,
        });
    let result = block_on(source.fetch(&CatalogRequest {
        access: CatalogAccess::HostManaged,
        endpoint: "/models",
        view: CatalogView::Picker,
    }));
    fixture.join().unwrap();
    let catalog = result.expect("a complete, valid native catalog");
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].id.as_str(), "gpt-5.6-luna");
    assert!(catalog[0].has_vision && catalog[0].supports_fast_mode);
    assert_eq!(catalog[0].reasoning_efforts[1].label(), "ultra");
}

#[test]
fn a_native_read_failure_is_not_lost_behind_a_full_body_backlog() {
    let expected = 1024 * 1024;
    let (url, fixture) = server(vec![b'x'; expected], Some(expected + 1));
    let response = block_on(NativeHttpTransport::new().send(HttpRequest::get(url))).unwrap();
    thread::sleep(READER_PAUSE);
    let (received, error) = block_on(async {
        let mut body = response.body;
        let mut received = 0;
        while let Some(chunk) = body.next().await {
            match chunk {
                Ok(chunk) => received += chunk.len(),
                Err(error) => return (received, Some(error)),
            }
        }
        (received, None)
    });
    fixture.join().unwrap();
    assert_eq!(received, expected);
    assert!(matches!(
        error,
        Some(HttpError::Transport {
            possibly_delivered: true,
            ..
        })
    ));
}

/// The deadline covers the whole request, so a loaded host can end it at `send`, before the body: still the
/// deadline settling, so `send` may fail with `Timeout`, and the fixture tolerates a client already gone.
#[test]
fn a_native_request_deadline_still_settles_after_body_backpressure() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/body", listener.local_addr().unwrap());
    let (release, released) = mpsc::channel();
    let fixture = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        let mut request = Vec::new();
        let mut byte = [0; 1];
        while !request.ends_with(b"\r\n\r\n") {
            if stream.read_exact(&mut byte).is_err() {
                return;
            }
            request.push(byte[0]);
        }
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(&vec![b'x'; 512 * 1024]);
        let _ = released.recv_timeout(WAIT);
    });
    let error = block_on(async {
        let response = match NativeHttpTransport::with_timeout(Duration::from_millis(75))
            .send(HttpRequest::get(url))
            .await
        {
            Ok(response) => response,
            Err(error) => return Some(error),
        };
        thread::sleep(READER_PAUSE);
        let mut body = response.body;
        while let Some(chunk) = body.next().await {
            if let Err(error) = chunk {
                return Some(error);
            }
        }
        None
    });
    let _ = release.send(());
    fixture.join().unwrap();
    assert!(matches!(
        error,
        Some(
            HttpError::Timeout
                | HttpError::Transport {
                    possibly_delivered: true,
                    ..
                }
        )
    ));
}

#[test]
fn dropping_a_backpressured_body_releases_the_native_worker_connection() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/body", listener.local_addr().unwrap());
    let (closed, closure) = mpsc::channel();
    let fixture = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        let mut request = Vec::new();
        let mut byte = [0; 1];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\n")
            .unwrap();
        let written = stream.write_all(&vec![b'x'; 512 * 1024]);
        let released = written.is_err()
            || match stream.read(&mut byte) {
                Ok(0) => true,
                Err(error) => matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                ),
                _ => false,
            };
        closed.send(released).unwrap();
    });
    let response = block_on(NativeHttpTransport::new().send(HttpRequest::get(url))).unwrap();
    thread::sleep(READER_PAUSE);
    drop(response);
    assert!(
        closure.recv_timeout(WAIT).unwrap(),
        "body drop must wake the blocked producer"
    );
    fixture.join().unwrap();
}
