//! Built terminal coverage for the resources and prompts `/mcp` reads through
//! the host-owned broker, and for what it does when the host will not answer.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::task::AtomicWaker;
use support::required_component;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::TerminalSize;
use trogonai_harness_wasmtime_host::mcp_broker::{BrokerReply, BrokerRequest, McpBrokerHandle, OwnerOperationEvent};
use trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::{client, types};
use trogonai_harness_wasmtime_host::terminal::trogonstack::trogonai::terminal_host::{
    Background, Cursor, InputReadiness, Rgb, TerminalError,
};
use trogonai_harness_wasmtime_host::{
    HostState, HostStores, NativeCapabilityOptions, NativeTerminalCapability, run_terminal_with_state,
};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream, StdoutStream};

/// What the host broker was asked for, in order.
type Asked = Vec<String>;

/// Types each command and waits for what it should paint, while `answer`
/// stands in for the native broker's features.
async fn terminal_asks(
    commands: &[(&str, &str)],
    answer: impl Fn(client::FeatureRequest) -> Result<client::Response, client::BrokerError>,
) -> anyhow::Result<(Asked, String)> {
    let path = required_component("trogonai-term.wasm");
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(8), capacity(8));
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
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi).with_mcp_broker(broker);
    let run = run_terminal_with_state(&path, state, None);

    let person = async {
        screen.wait_for("┃").await?;
        for (command, expected) in commands {
            keys.press(command.as_bytes());
            keys.press(b"\r");
            screen.wait_for(expected).await?;
        }
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };
    let native = async {
        let mut asked = Asked::new();
        while let Some(command) = owner.recv().await {
            let (request, reply) = command.into_parts();
            match request {
                BrokerRequest::Configured => {
                    let _ = reply.send(Ok(BrokerReply::Configured(vec![docs_server(), broken_server()])));
                }
                BrokerRequest::ListTools { server, .. } => {
                    assert_eq!(server.value, "broken", "docs offers no tools");
                    let _ = reply.send(Err(client::BrokerError::Unavailable));
                }
                BrokerRequest::Feature {
                    server,
                    request,
                    events,
                    ..
                } => {
                    assert_eq!(server.value, "docs");
                    asked.push(format!("{request:?}"));
                    match answer(request) {
                        Ok(response) => {
                            let _ = reply.send(Ok(BrokerReply::Accepted));
                            let _ = events.try_send(Ok(OwnerOperationEvent::EngineRequest(1)));
                            let _ = events.try_send(Ok(OwnerOperationEvent::Completed(response)));
                        }
                        Err(error) => {
                            let _ = reply.send(Err(error));
                        }
                    }
                }
                _ => panic!("/mcp browsing asked the broker for something other than a read"),
            }
        }
        asked
    };

    let Ok((ran, person, asked)) =
        tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person, native) }).await
    else {
        anyhow::bail!("the terminal did not come down; screen={:?}", screen.text());
    };
    person.map_err(|error| anyhow::anyhow!("{error}; screen={:?}", screen.text()))?;
    ran?;
    Ok((asked, screen.text()))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_pages_through_resources_past_a_server_that_is_down() -> anyhow::Result<()> {
    let (asked, _) = terminal_asks(
        &[
            ("/mcp list", "tools=failed"),
            ("/mcp resource list docs", "second-page"),
        ],
        |request| match request {
            client::FeatureRequest::ListResources(cursor) => Ok(client::Response::Resources(match cursor.as_deref() {
                None => resource_page("first-page", Some("next")),
                Some("next") => resource_page("second-page", None),
                Some(other) => panic!("unexpected cursor {other}"),
            })),
            other => panic!("unexpected request {other:?}"),
        },
    )
    .await?;
    assert_eq!(asked.len(), 2, "{asked:?}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_says_the_host_refused_and_asks_nothing_it_is_not_offered() -> anyhow::Result<()> {
    let (asked, text) = terminal_asks(
        &[
            ("/mcp resource read docs file:///secret", "the host denied MCP access"),
            ("/mcp prompt list docs", "MCP prompts are unavailable here."),
            ("/mcp resource list nowhere", "no MCP server is named"),
            ("/mcp add docs node server.js", "this session cannot do that"),
        ],
        |request| match request {
            client::FeatureRequest::ReadResource(_) => Err(client::BrokerError::Denied),
            other => panic!("unexpected request {other:?}"),
        },
    )
    .await?;
    assert_eq!(asked.len(), 1, "only the offered feature reached the host: {asked:?}");
    assert!(!text.contains("untrusted_external"), "nothing was rendered: {text}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_stops_a_listing_that_repeats_its_cursor() -> anyhow::Result<()> {
    let (asked, _) = terminal_asks(
        &[("/mcp resource list docs", "repeated a page")],
        |request| match request {
            client::FeatureRequest::ListResources(_) => {
                Ok(client::Response::Resources(resource_page("again", Some("again"))))
            }
            other => panic!("unexpected request {other:?}"),
        },
    )
    .await?;
    assert_eq!(asked.len(), 2, "{asked:?}");
    Ok(())
}

fn resource_page(name: &str, next: Option<&str>) -> types::ResourcePage {
    types::ResourcePage {
        items: vec![types::ResourceDescriptor {
            uri: format!("file:///{name}"),
            name: name.to_owned(),
            title: None,
            description: None,
            mime_type: None,
            size: None,
            icons_json: None,
            annotations_json: None,
            metadata_json: None,
        }],
        next_cursor: next.map(str::to_owned),
    }
}

fn docs_server() -> client::ConfiguredServer {
    server("docs", false, true)
}

fn broken_server() -> client::ConfiguredServer {
    server("broken", true, false)
}

fn server(name: &str, tools: bool, resources: bool) -> client::ConfiguredServer {
    client::ConfiguredServer {
        id: client::ServerId { value: name.into() },
        state: client::ServerState::Ready,
        authentication: client::AuthenticationState::Ready,
        info: None,
        capabilities: types::Capabilities {
            tools,
            resources,
            resource_templates: false,
            prompts: false,
            completion: false,
            elicitation_form: false,
            elicitation_url: false,
            tools_list_changed: false,
            resources_list_changed: false,
            prompts_list_changed: false,
            resources_subscribe: false,
        },
    }
}

fn capacity(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("non-zero capacity")
}

/// What a person types, delivered to the guest as its terminal stdin.
#[derive(Clone, Default)]
struct Keys {
    state: Arc<KeysState>,
}

#[derive(Default)]
struct KeysState {
    bytes: Mutex<VecDeque<u8>>,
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

    fn readable(&self) -> bool {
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
        if read(buffer) > 0 {
            return Poll::Ready(Ok(()));
        }
        self.state.waker.register(context.waker());
        if read(buffer) > 0 {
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
    changed: Arc<tokio::sync::Notify>,
}

impl Screen {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes.lock().expect("screen")).into_owned()
    }

    async fn wait_for(&self, expected: &str) -> anyhow::Result<()> {
        tokio::time::timeout(support::HANG_GUARD, async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if self.text().contains(expected) {
                    break;
                }
                changed.await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("the terminal never painted {expected:?}"))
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
            changed: self.changed.clone(),
        })
    }
}

struct ScreenWriter {
    bytes: Arc<Mutex<Vec<u8>>>,
    changed: Arc<tokio::sync::Notify>,
}

impl AsyncWrite for ScreenWriter {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, data: &[u8]) -> Poll<std::io::Result<usize>> {
        self.bytes.lock().expect("screen").extend_from_slice(data);
        self.changed.notify_waiters();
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
        if self.keys.readable() {
            return Ok(InputReadiness::Readable);
        }
        // The native poll blocks on the descriptor; this one rests briefly so
        // an idle guest does not spin, but never for long, since the executor
        // that feeds the keys and answers the broker shares this thread.
        let rest = timeout_ms.map_or(5, |millis| millis.min(5));
        if rest > 0 {
            std::thread::sleep(Duration::from_millis(u64::from(rest)));
        }
        Ok(if self.keys.readable() {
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
