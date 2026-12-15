//! Built terminal component: Ctrl+O opens the full transcript on the
//! alternate screen, Escape or Ctrl+O gives the inline view back, and an
//! approval or question that arrives while it is open takes the terminal.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use futures_util::task::AtomicWaker;
use support::required_component;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::{
    FinishReason, Message, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::TerminalSize;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::terminal::trogonstack::trogonai::terminal_host::{
    Background, Cursor, InputReadiness, Rgb, TerminalError,
};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeTerminalCapability,
    run_terminal_with_state,
};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream, StdoutStream};

const WAIT: Duration = Duration::from_secs(60);
const ALTERNATE_SCREEN_ENTER: &str = "\x1b[?1049h";
const ALTERNATE_SCREEN_LEAVE: &str = "\x1b[?1049l";
const WELCOME: &str = "Run /help for commands";
const HINT: &str = "ctrl+o close";
const CONFIRM: &str = "1. Confirm";
const FINISHED: &str = "HANDOFF_TURN_FINISHED";
/// Long enough that Ctrl+O has certainly opened the screen before the held
/// call, and so the prompt it raises, reaches the guest.
const TOOL_CALL_DELAY: Duration = Duration::from_secs(2);

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_opens_the_full_transcript_on_ctrl_o_and_closes_it_on_escape_or_ctrl_o() -> anyhow::Result<()> {
    let path = required_component("trogonai-term.wasm").expect("component required");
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
    let run = run_terminal_with_state(&path, state, None);
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"keep this");
        screen.wait_for(|text| text.contains("keep this")).await?;

        for (open, close, how) in [
            (&b"\x0f"[..], &b"\x1b"[..], "Ctrl+O then Escape"),
            (&b"\x1b[111;5u"[..], &b"\x0f"[..], "CSI-u Ctrl+O then Ctrl+O"),
        ] {
            let before = screen.len();
            keys.press(open);
            screen
                .wait_for_since(before, |text| {
                    text.contains(ALTERNATE_SCREEN_ENTER) && text.contains(HINT)
                })
                .await?;
            let shown = screen.visible();
            assert!(
                shown.alternate,
                "{how}: the full transcript is not on the alternate screen"
            );
            assert!(
                shown.text.contains(WELCOME),
                "{how}: the transcript is missing:\n{}",
                shown.text
            );
            assert!(
                !shown.text.contains("keep this"),
                "{how}: the composer shows through:\n{}",
                shown.text
            );

            let before = screen.len();
            keys.press(close);
            screen
                .wait_for_since(before, |text| text.contains(ALTERNATE_SCREEN_LEAVE))
                .await?;
            // The inline frame repaints after the switch back.
            tokio::time::sleep(Duration::from_millis(200)).await;
            let shown = screen.visible();
            assert!(!shown.alternate, "{how}: the alternate screen stayed up");
            assert!(
                !shown.text.contains(HINT),
                "{how}: the hint stayed on the inline view:\n{}",
                shown.text
            );
            assert!(
                shown.text.contains(WELCOME) && shown.text.contains("keep this"),
                "{how}: the inline view did not come back with its draft:\n{}",
                shown.text
            );
        }
        keys.press(&[3]);
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(WAIT, async { tokio::try_join!(run, person).map(|_| ()) }).await??;
    Ok(())
}

/// Answers the first request with a held-back tool call and the second with
/// a closing reply, recording both.
struct HeldCallProvider {
    call: HeldCall,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
}

/// The tool call a journey's provider holds back.
#[derive(Clone, Copy)]
struct HeldCall {
    name: &'static str,
    arguments: fn() -> serde_json::Value,
}

#[async_trait]
impl HostProviderBackend for HeldCallProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model id")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let first = {
            let mut requests = self.requests.lock().expect("requests");
            requests.push(request);
            requests.len() == 1
        };
        let completion = if first {
            tokio::time::sleep(TOOL_CALL_DELAY).await;
            ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("handoff-call").expect("call id"),
                    ToolName::new(self.call.name).expect("tool name"),
                    (self.call.arguments)().to_string(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            }
        } else {
            ProviderCompletion {
                content: Some(FINISHED.into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            }
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }
}

/// A prompt that arrives while the full transcript is open: what the guest
/// is asked to call, what the prompt shows, and how the person answers it.
struct Handoff {
    call: HeldCall,
    prompt_marker: &'static str,
    answer: &'static [u8],
    expected_result: &'static str,
}

/// Opens the full transcript while the provider holds back `handoff.call`,
/// then checks that the prompt it raises closes the screen, shows on the
/// inline view, takes the answer, and that the result reaches the provider.
async fn prompt_arriving_under_the_full_transcript_takes_the_terminal(handoff: Handoff) -> anyhow::Result<()> {
    let path = required_component("trogonai-term.wasm").expect("component required");
    let workspace = tempfile::Builder::new()
        .prefix("trogonai-full-transcript-handoff")
        .tempdir()?;
    let root = workspace.path().canonicalize()?;
    std::fs::write(root.join("control.txt"), "HANDOFF_REAL_READ")?;
    let keys = Keys::default();
    let screen = Screen::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_tool_roles(support::file_tool_roles(&root).await?)
        .with_workspace_info(WorkspaceInfo {
            root: root.to_string_lossy().into_owned(),
            cwd: root.to_string_lossy().into_owned(),
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: true,
            permission: CommandPermission::Prompt,
        })
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi).with_provider_service(
        support::host_provider_service(Arc::new(HeldCallProvider {
            call: handoff.call,
            requests: requests.clone(),
        })),
    );
    let run = run_terminal_with_state(&path, state, None);
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/model rust/test1\r");
        screen.wait_for(|text| text.contains("model: rust/test1")).await?;
        keys.press(b"/permissions ask\r");
        screen.wait_for(|text| text.contains("permissions: ask")).await?;

        keys.press(b"run the handoff journey\r");
        let before = screen.len();
        keys.press(b"\x0f");
        screen
            .wait_for_since(before, |text| {
                text.contains(ALTERNATE_SCREEN_ENTER) && text.contains(HINT)
            })
            .await?;
        assert!(
            screen.visible().alternate,
            "Ctrl+O did not open the full transcript before the prompt"
        );
        assert!(
            !screen.text()[before..].contains(handoff.prompt_marker),
            "the prompt arrived before the screen opened, so nothing was handed off"
        );

        let opened = screen.len();
        tokio::time::timeout(
            TOOL_CALL_DELAY + Duration::from_secs(10),
            screen.wait_for_since(opened, |text| {
                text.contains(ALTERNATE_SCREEN_LEAVE) && text.contains(handoff.prompt_marker)
            }),
        )
        .await
        .map_err(|_| anyhow::anyhow!("the prompt stayed hidden behind the full transcript"))??;
        // The prompt's frame can follow the switch back in a later write.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let shown = screen.visible();
        assert!(
            !shown.alternate,
            "the prompt stayed hidden behind the full transcript:\n{}",
            shown.text
        );
        assert!(
            shown.text.contains(handoff.prompt_marker) && !shown.text.contains(HINT),
            "the inline view does not show the prompt:\n{}",
            shown.text
        );
        assert_eq!(
            requests.lock().expect("requests").len(),
            1,
            "the provider waits for the answer"
        );

        // The answer reaches the prompt, not the closed transcript screen.
        keys.press(handoff.answer);
        screen.wait_for(|text| text.contains(FINISHED)).await?;
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    // try_join so a failed expectation ends the journey at once rather than
    // waiting on a guest that is still running.
    tokio::time::timeout(WAIT, async { tokio::try_join!(run, person).map(|_| ()) })
        .await
        .map_err(|_| anyhow::anyhow!("handoff journey timed out: {}", screen.text()))?
        .map_err(|error| anyhow::anyhow!("{error}: {}", screen.text()))?;

    let requests = requests.lock().expect("requests");
    assert_eq!(requests.len(), 2, "the answered call ran once");
    let (content, status) = requests[1]
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult {
                tool_call_id,
                content,
                status,
                ..
            } if tool_call_id.as_str() == "handoff-call" => Some((content, status)),
            _ => None,
        })
        .expect("the answered result reaches the provider");
    assert_eq!(*status, ToolStatus::Success, "{content}");
    assert!(content.contains(handoff.expected_result), "{content}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_gives_an_approval_arriving_under_the_full_transcript_the_terminal() -> anyhow::Result<()> {
    prompt_arriving_under_the_full_transcript_takes_the_terminal(Handoff {
        call: HeldCall {
            name: "read_file",
            arguments: || serde_json::json!({"path": "control.txt"}),
        },
        prompt_marker: CONFIRM,
        answer: b"1",
        expected_result: "HANDOFF_REAL_READ",
    })
    .await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_gives_a_question_arriving_under_the_full_transcript_the_terminal() -> anyhow::Result<()> {
    prompt_arriving_under_the_full_transcript_takes_the_terminal(Handoff {
        call: HeldCall {
            name: "ask_user_question",
            arguments: || {
                serde_json::json!({"questions": [{
                    "question": "Which handoff answer?",
                    "options": [{"label": "HANDOFF_FIRST"}, {"label": "HANDOFF_SECOND"}],
                }]})
            },
        },
        prompt_marker: "Which handoff answer?",
        answer: b"2",
        expected_result: "HANDOFF_SECOND",
    })
    .await
}

/// What a 24x80 terminal shows after the bytes written so far.
struct Visible {
    text: String,
    alternate: bool,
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

    fn len(&self) -> usize {
        self.bytes.lock().expect("screen").len()
    }

    fn visible(&self) -> Visible {
        let mut grid = Grid::new(80, 24).expect("the scripted size is valid");
        grid.set_defer_sync_updates(false);
        grid.feed(&self.bytes.lock().expect("screen"))
            .expect("the guest writes valid VT output");
        let mut text = String::new();
        for row in 1..=24 {
            grid.row_text_trimmed(row, &mut text);
            text.push('\n');
        }
        let alternate = grid
            .render_snapshot()
            .expect("the grid renders")
            .modes()
            .alternate_screen;
        Visible { text, alternate }
    }

    async fn wait_for_since(&self, offset: usize, ready: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        self.wait_for(|_| {
            let bytes = self.bytes.lock().expect("screen");
            ready(&String::from_utf8_lossy(&bytes[offset.min(bytes.len())..]))
        })
        .await
    }

    async fn wait_for(&self, ready: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        tokio::time::timeout(WAIT, async {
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
