//! Built terminal usage through explicit host authority and the existing WASI HTTP ABI.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::task::AtomicWaker;
use support::required_component;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use trogonai_harness_auth::SelectedCredential;
use trogonai_harness_host::{CancelToken, HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_types::{Credential, CredentialSource};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::TerminalSize;
use trogonai_harness_wasmtime_host::terminal::trogonstack::trogonai::terminal_host::{
    Background, Cursor, InputReadiness, Rgb, TerminalError,
};
use trogonai_harness_wasmtime_host::usage_http::{UsageAuthority, UsageHttpGrant};
use trogonai_harness_wasmtime_host::{
    HostState, HostStores, NativeCapabilityOptions, NativeTerminalCapability, run_terminal_with_state,
};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream, StdoutStream};

const KEY: &str = "usage-fixture-private-key";

struct Authority;

#[async_trait]
impl UsageAuthority for Authority {
    async fn resolve(&self, _: &CancelToken) -> Result<SelectedCredential, HttpError> {
        Ok(SelectedCredential::new(
            Credential::new(KEY).unwrap(),
            CredentialSource::AiGatewayApiKey,
        ))
    }
}

#[derive(Default)]
struct Reports {
    reads: AtomicUsize,
    hold: AtomicBool,
    held: AtomicBool,
    fail: AtomicBool,
    dropped: Arc<AtomicBool>,
    sent: Mutex<Vec<HttpRequest>>,
}

struct Held(Arc<AtomicBool>);

impl futures_util::Stream for Held {
    type Item = Result<bytes::Bytes, HttpError>;
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl HttpTransport for Reports {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.sent.lock().unwrap().push(request);
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err(HttpError::Transport {
                message: format!("upstream error carrying {KEY}"),
                possibly_delivered: false,
            });
        }
        if self.hold.load(Ordering::SeqCst) {
            self.held.store(true, Ordering::SeqCst);
            return Ok(HttpResponse {
                status: 200,
                headers: Default::default(),
                body: Box::pin(Held(self.dropped.clone())),
            });
        }
        let body = serde_json::json!({ "results": [{ "model": format!("test/{KEY}"), "request_count": 3, "input_tokens": 10, "output_tokens": 20, "cached_input_tokens": 15, "cache_creation_input_tokens": 5, "reasoning_tokens": 4, "total_cost": 1.25 }] });
        Ok(HttpResponse {
            status: 200,
            headers: Default::default(),
            body: Box::pin(futures_util::stream::iter([Ok(bytes::Bytes::from(body.to_string()))])),
        })
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_refreshes_usage_and_keeps_reading_keys_while_the_host_waits() -> anyhow::Result<()> {
    let path = required_component("trogonai-term.wasm");
    let keys = Keys::default();
    let screen = Screen::default();
    let reports = Arc::new(Reports::default());
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities =
        NativeCapabilityOptions::default().with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let grant = UsageHttpGrant::new(
        Arc::new(Authority),
        reports.clone(),
        Arc::new(trogonai_harness_host_native::BlockingTimer),
    );
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi).with_http_hooks(grant);
    let run = run_terminal_with_state(&path, state, None);
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/usage\r");
        screen
            .wait_for(|text| text.contains("[redacted]") && text.contains("1.25"))
            .await?;
        assert!(reports.reads.load(Ordering::SeqCst) >= 1);
        reports.hold.store(true, Ordering::SeqCst);
        assert!(!screen.text().contains(KEY));
        keys.press(b"r");
        screen.wait_for(|_| reports.held.load(Ordering::SeqCst)).await?;
        let before = screen.text().len();
        keys.press(b"\t");
        screen.wait_for(|text| text.len() > before && !keys.pending()).await?;
        assert!(!reports.dropped.load(Ordering::SeqCst));
        keys.press(&[3]);
        screen.wait_for(|_| reports.dropped.load(Ordering::SeqCst)).await?;
        assert!(!screen.text().contains(KEY));
        for request in reports.sent.lock().unwrap().iter() {
            assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
            assert_eq!(request.method, trogonai_harness_host::Method::Get);
            assert!(request.url.starts_with("https://ai-gateway.vercel.sh/v1/report?"));
        }
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person).map(|_| ()) }).await??;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_reports_refused_usage_when_host_denies_grant() -> anyhow::Result<()> {
    struct Denied;
    #[async_trait]
    impl UsageAuthority for Denied {
        async fn resolve(&self, _: &CancelToken) -> Result<SelectedCredential, HttpError> {
            Err(HttpError::InvalidRequest("no authorized account".to_owned()))
        }
    }

    let reports = Arc::new(Reports::default());
    let grant = UsageHttpGrant::new(
        Arc::new(Denied),
        reports.clone(),
        Arc::new(trogonai_harness_host_native::BlockingTimer),
    );
    usage_failure(Some(grant), "AI Gateway refused this sign-in").await?;
    assert_eq!(reports.reads.load(Ordering::SeqCst), 0);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_without_http_hooks_cannot_reach_usage_service() -> anyhow::Result<()> {
    usage_failure(None, "couldn't reach AI Gateway").await
}

async fn usage_failure(grant: Option<UsageHttpGrant>, expected: &str) -> anyhow::Result<()> {
    let path = required_component("trogonai-term.wasm");
    let keys = Keys::default();
    let screen = Screen::default();
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities =
        NativeCapabilityOptions::default().with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi);
    let state = match grant {
        Some(grant) => state.with_http_hooks(grant),
        None => state,
    };
    let run = run_terminal_with_state(&path, state, None);
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/usage\r");
        screen
            .wait_for(|text| text.contains(expected) && text.contains("press r to retry"))
            .await?;
        assert!(!screen.text().contains(KEY));
        let before = screen.text().len();
        keys.press(&[3]);
        screen.wait_for(|text| text.len() > before && !keys.pending()).await?;
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person).map(|_| ()) }).await??;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_keeps_cached_usage_and_scrubs_errors_when_refresh_fails() -> anyhow::Result<()> {
    let path = required_component("trogonai-term.wasm");
    let keys = Keys::default();
    let screen = Screen::default();
    let reports = Arc::new(Reports::default());
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities =
        NativeCapabilityOptions::default().with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let grant = UsageHttpGrant::new(
        Arc::new(Authority),
        reports.clone(),
        Arc::new(trogonai_harness_host_native::BlockingTimer),
    );
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi).with_http_hooks(grant);
    let run = run_terminal_with_state(&path, state, None);
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/usage\r");
        screen
            .wait_for(|text| text.contains("[redacted]") && text.contains("1.25"))
            .await?;
        let reads_before = reports.reads.load(Ordering::SeqCst);
        reports.fail.store(true, Ordering::SeqCst);
        keys.press(b"r");
        screen
            .wait_for(|text| {
                reports.reads.load(Ordering::SeqCst) > reads_before && text.contains("AI Gateway error, last updated")
            })
            .await?;
        let text = screen.text();
        assert!(text.contains("1.25"));
        assert!(!text.contains(KEY));
        let before = screen.text().len();
        keys.press(&[3]);
        screen.wait_for(|text| text.len() > before && !keys.pending()).await?;
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person).map(|_| ()) }).await??;
    Ok(())
}

#[derive(Clone, Default)]
struct Keys {
    state: Arc<KeysState>,
}

#[derive(Default)]
struct KeysState {
    bytes: Mutex<VecDeque<u8>>,
    closed: AtomicBool,
    waker: AtomicWaker,
}

impl Keys {
    fn press(&self, bytes: &[u8]) {
        self.state
            .bytes
            .lock()
            .expect("key queue")
            .extend(bytes.iter().copied());
        self.state.waker.wake();
    }

    fn pending(&self) -> bool {
        !self.state.bytes.lock().expect("key queue").is_empty()
    }
}

impl IsTerminal for Keys {
    fn is_terminal(&self) -> bool {
        true
    }
}

impl StdinStream for Keys {
    fn async_stream(&self) -> Box<dyn AsyncRead + Send + Sync> {
        Box::new(KeysReader {
            state: Arc::clone(&self.state),
        })
    }
}

struct KeysReader {
    state: Arc<KeysState>,
}

impl AsyncRead for KeysReader {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let read = |buffer: &mut ReadBuf<'_>| {
            let mut bytes = self.state.bytes.lock().expect("key queue");
            let count = bytes.len().min(buffer.remaining());
            if count > 0 {
                let chunk = bytes.drain(..count).collect::<Vec<_>>();
                buffer.put_slice(&chunk);
            }
            count
        };
        if read(buffer) > 0 || self.state.closed.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        self.state.waker.register(context.waker());
        if read(buffer) > 0 || self.state.closed.load(Ordering::SeqCst) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}

/// Everything the guest painted, as its terminal stdout and stderr.
#[derive(Clone, Default)]
struct Screen {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl Screen {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes.lock().expect("screen")).into_owned()
    }

    async fn wait_for(&self, ready: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        tokio::time::timeout(support::HANG_GUARD, async {
            while !ready(&self.text()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("the terminal never painted what was waited for"))
    }
}

impl IsTerminal for Screen {
    fn is_terminal(&self) -> bool {
        true
    }
}

impl StdoutStream for Screen {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(ScreenWriter {
            bytes: Arc::clone(&self.bytes),
        })
    }
}

struct ScreenWriter {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl AsyncWrite for ScreenWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        self.bytes.lock().expect("screen").extend_from_slice(data);
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A terminal that is always 24x80, dark, and readable exactly when a key
/// is waiting.
struct ScriptedTerminal {
    keys: Keys,
}

impl NativeTerminalCapability for ScriptedTerminal {
    fn size(&self) -> Result<TerminalSize, TerminalError> {
        Ok(TerminalSize { columns: 80, rows: 24 })
    }

    fn poll_input(&self, timeout_ms: Option<u32>) -> Result<InputReadiness, TerminalError> {
        if self.keys.pending() {
            return Ok(InputReadiness::Readable);
        }
        // The native poll blocks on the descriptor; this one rests briefly so
        // an idle guest does not spin, but never for long, since the executor
        // that feeds the keys and answers the broker shares this thread.
        let rest = timeout_ms.map_or(5, |millis| millis.min(5));
        if rest > 0 {
            std::thread::sleep(Duration::from_millis(u64::from(rest)));
        }
        Ok(if self.keys.pending() {
            InputReadiness::Readable
        } else {
            InputReadiness::TimedOut
        })
    }

    fn set_title(&self, _: String) -> Result<(), TerminalError> {
        Ok(())
    }

    fn set_raw_mode(&self, _: bool) -> Result<(), TerminalError> {
        Ok(())
    }

    fn cursor_position(&self) -> Result<Cursor, TerminalError> {
        Ok(Cursor { row: 1, column: 1 })
    }

    fn query_background(&self) -> Result<Background, TerminalError> {
        Ok(Background {
            light: false,
            color: Rgb {
                red: 0,
                green: 0,
                blue: 0,
            },
        })
    }
}
