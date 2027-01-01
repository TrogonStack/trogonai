//! Built terminal coverage for `/mcp` over the host-owned MCP broker.
//!
//! The terminal guest is driven in-process: a scripted stdin and a fake
//! terminal capability stand in for the PTY, so the test can type `/mcp`,
//! read what the guest painted, and see which broker requests it made.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/native_image_disk.rs"]
mod native_image_disk;
mod support;
#[path = "support/terminal_parity_policy.rs"]
mod terminal_parity_policy;
#[path = "terminal_mcp_component/turns_tests.rs"]
mod turns_tests;

use std::collections::VecDeque;
use std::num::NonZeroUsize;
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
use trogonai_harness_host::memory::{ScriptedAction, ScriptedSandbox};
use trogonai_harness_host::script_sandbox::{ScriptLimits, ScriptSandbox};
use trogonai_harness_host::{ScriptRequest, ToolRequest};
use trogonai_harness_session::durable_state::DecodeLimits;
use trogonai_harness_session::durable_state_codec::decode_state;
use trogonai_harness_session::session_envelope::decode_session_envelope;
use trogonai_harness_session::session_envelope::encode_session_envelope;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn, InterruptedHistoryTurn};
use trogonai_harness_types::{
    ContentHash, FinishReason, Message, ModelId, ProviderCompletion, ProviderUsage, ToolCall, ToolCallId, ToolName,
    ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::TerminalSize;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{session_store, types as store_types};
use trogonai_harness_wasmtime_host::mcp_broker::{
    BrokerReply, BrokerRequest, McpBrokerHandle, OwnerOperationEvent, OwnerSelectedTool, SelectionId,
};
use trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::{client, types};
use trogonai_harness_wasmtime_host::terminal::trogonstack::trogonai::terminal_host::{
    Background, Cursor, InputReadiness, Rgb, TerminalError,
};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, NativeTerminalCapability,
    run_terminal_with_state,
};
use trogonai_harness_wasmtime_host::{SessionBackend, StorageFuture, StoreScope};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream, StdoutStream};

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_answers_mcp_from_the_hosts_configured_servers() -> anyhow::Result<()> {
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
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/mcp list\r");
        screen.wait_for(|text| text.contains("tools=1: search")).await?;
        keys.press(b"/mcp\r");
        screen
            .wait_for(|text| text.contains("MCP: 1 server \u{2014} 1 ready"))
            .await?;
        keys.press(b"/mcp add docs node server.js\r");
        screen
            .wait_for(|text| text.contains("mcp: this session cannot do that"))
            .await?;
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };

    let native = async {
        let mut configured = 0_usize;
        let mut listed = 0_usize;
        while let Some(command) = owner.recv().await {
            let (request, reply) = command.into_parts();
            match request {
                BrokerRequest::Configured => {
                    configured += 1;
                    let _ = reply.send(Ok(BrokerReply::Configured(vec![configured_server()])));
                }
                BrokerRequest::ListTools { server, cursor } => {
                    assert_eq!(server.value, "docs");
                    assert!(cursor.is_none());
                    listed += 1;
                    let _ = reply.send(Ok(BrokerReply::Tools(tool_page())));
                }
                other => panic!("the terminal asked the broker for {}", request_name(&other)),
            }
        }
        (configured, listed)
    };

    let Ok((ran, person, (configured, listed))) =
        tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person, native) }).await
    else {
        anyhow::bail!(
            "the terminal did not come down after Ctrl-D; screen={:?}",
            screen.text()
        );
    };
    person.map_err(|error| anyhow::anyhow!("{error}; screen={:?}", screen.text()))?;
    ran?;
    assert_eq!(configured, 3, "every /mcp reads the host's configured servers afresh");
    assert_eq!(listed, 3, "every /mcp lists the tools of a server that has them");

    let text = screen.text();
    assert!(
        text.contains("MCP servers (1 server):"),
        "the listing names how many servers the host configured: {text}"
    );
    assert!(
        text.contains("docs state=ready auth=ready"),
        "the listing repeats the broker's server state: {text}"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_streams_a_prompt_and_refuses_a_command_it_cannot_run() -> anyhow::Result<()> {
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
    // A sandbox without a broker gives a program nothing to call, so it offers no
    // code mode; `Answering` asserts no MCP tool is offered.
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi)
        .with_provider_service(support::host_provider_service(Arc::new(Answering)))
        .with_script_sandbox(scripted_program(), ScriptLimits::default());
    let run = run_terminal_with_state(&path, state, None);

    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/models\r");
        screen.wait_for(|text| text.contains("rust/test1")).await?;
        keys.press(b"/model rust/test1\r");
        screen.wait_for(|text| text.contains("model: rust/test1")).await?;
        keys.press(b"/permissions ask\r");
        screen.wait_for(|text| text.contains("permissions: ask")).await?;
        keys.press(b"hello\r");
        screen.wait_for(|text| text.contains("settled answer")).await?;
        keys.press(b"/login\r");
        screen
            .wait_for(|text| text.contains("this session cannot do that"))
            .await?;
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };

    let Ok((ran, person)) = tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person) }).await else {
        anyhow::bail!(
            "the terminal did not come down after Ctrl-D; screen={:?}",
            screen.text()
        );
    };
    person.map_err(|error| anyhow::anyhow!("{error}; screen={:?}", screen.text()))?;
    ran?;
    Ok(())
}

struct Answering;

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_calls_an_mcp_tool_the_person_approves() -> anyhow::Result<()> {
    mcp_call_journey(true).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_makes_no_mcp_call_the_person_denies() -> anyhow::Result<()> {
    mcp_call_journey(false).await
}

/// The model selects the host's `docs` search tool and calls it; the person at
/// the terminal is asked, and the call reaches the host's broker only if they
/// approve.
async fn mcp_call_journey(approve: bool) -> anyhow::Result<()> {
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
    let model = Arc::new(McpCalling::default());
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi)
        .with_mcp_broker(broker)
        .with_provider_service(support::host_provider_service(model.clone()));
    let run = run_terminal_with_state(&path, state, None);

    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/model rust/test1\r");
        screen.wait_for(|text| text.contains("model: rust/test1")).await?;
        keys.press(b"/permissions ask\r");
        screen.wait_for(|text| text.contains("permissions: ask")).await?;
        keys.press(b"search the docs\r");
        screen.wait_for(|text| text.contains("1. Confirm")).await?;
        keys.press(if approve { b"1" } else { b"3" });
        screen.wait_for(|text| text.contains(MCP_DONE)).await?;
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };

    let native = answer_docs_search(&mut owner);

    let Ok((ran, person, (selects, calls))) =
        tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person, native) }).await
    else {
        anyhow::bail!(
            "the terminal did not come down after Ctrl-D; screen={:?}",
            screen.text()
        );
    };
    person.map_err(|error| anyhow::anyhow!("{error}; screen={:?}", screen.text()))?;
    ran?;
    assert_eq!(selects, 1, "the model's selection reaches the broker once");
    assert_eq!(
        calls,
        usize::from(approve),
        "the call reaches the broker only once the person approves it"
    );
    let result = model
        .last_result
        .lock()
        .expect("recorded result")
        .clone()
        .expect("the model is told how its MCP call ended");
    if approve {
        assert_eq!(result.0, ToolStatus::Success, "{result:?}");
        assert!(result.1.contains("docs result"), "{result:?}");
    } else {
        assert_eq!(result.0, ToolStatus::Denied, "{result:?}");
    }
    Ok(())
}

/// Answers the host broker's side of a docs search, as a configured server
/// would: listing, watching, selecting, validating and running the tool.
/// Returns how many selections and calls reached it.
async fn answer_docs_search(owner: &mut trogonai_harness_wasmtime_host::mcp_broker::McpBrokerOwner) -> (usize, usize) {
    let mut calls = 0_usize;
    let mut selects = 0_usize;
    while let Some(command) = owner.recv().await {
        let (request, reply) = command.into_parts();
        match request {
            BrokerRequest::Configured => {
                let _ = reply.send(Ok(BrokerReply::Configured(vec![configured_server()])));
            }
            BrokerRequest::ListTools { .. } => {
                let _ = reply.send(Ok(BrokerReply::Tools(tool_page())));
            }
            BrokerRequest::Watch { .. } => {
                let _ = reply.send(Ok(BrokerReply::Accepted));
            }
            BrokerRequest::SelectTool { server, name } => {
                assert_eq!(server.value, "docs");
                assert_eq!(name, "search");
                selects += 1;
                let _ = reply.send(Ok(BrokerReply::Selected(Box::new(Some(selected_tool())))));
            }
            BrokerRequest::Validate { arguments_json, .. } => {
                assert_eq!(arguments_json, "{}");
                let _ = reply.send(Ok(BrokerReply::Validation(client::Validation::Valid)));
            }
            BrokerRequest::Call {
                selection,
                arguments_json,
                events,
                ..
            } => {
                assert_eq!(selection, SelectionId::new(7));
                assert_eq!(arguments_json, "{}");
                calls += 1;
                let _ = reply.send(Ok(BrokerReply::Accepted));
                let _ = events.try_send(Ok(OwnerOperationEvent::Completed(client::Response::Tool(
                    types::ToolCallResult {
                        status: types::CallStatus::Success,
                        content: vec![types::Content {
                            value: types::ContentValue::Text("docs result".into()),
                            annotations_json: None,
                            metadata_json: None,
                        }],
                        structured_json: None,
                        metadata_json: None,
                        is_error: false,
                    },
                ))));
            }
            other => panic!("the terminal asked the broker for {}", request_name(&other)),
        }
    }
    (selects, calls)
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_runs_a_code_mode_program_whose_call_the_person_approves() -> anyhow::Result<()> {
    code_mode_journey(scripted_program(), true).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_refuses_a_code_mode_call_the_person_denies() -> anyhow::Result<()> {
    code_mode_journey(scripted_program(), false).await
}

// Always ignored, so a skip `cfg_attr` would only add a second `ignore`,
// which rustc refuses as an unused attribute.
#[ignore = "needs target/components/trogonai-term.wasm and trogonai-script-sandbox.wasm; run mise run harness:component-term component-script-sandbox"]
#[tokio::test]
async fn built_terminal_runs_a_real_javascript_program_whose_call_reaches_the_broker() -> anyhow::Result<()> {
    let path =
        support::component_artifact("trogonai-script-sandbox.wasm").expect("the script sandbox component is built");
    let sandbox = trogonai_harness_host_native::script_sandbox::WasmScriptSandbox::from_file(&path)
        .expect("the script sandbox component loads");
    code_mode_journey(Arc::new(sandbox), true).await
}

/// A program that browses the host's catalogue, calls the docs search tool, and
/// returns what it was answered.
fn scripted_program() -> Arc<dyn ScriptSandbox> {
    Arc::new(ScriptedSandbox::new(vec![
        ScriptedAction::Ask(ScriptRequest::ListServers),
        ScriptedAction::Call(ToolRequest::new("mcp__docs__search", "{}")),
        ScriptedAction::ReturnAnswers,
    ]))
}

/// The model writes a code-mode program that calls the host's docs search tool.
/// The person is asked about that call, as about a direct one, and it reaches
/// the broker only if they approve it.
async fn code_mode_journey(sandbox: Arc<dyn ScriptSandbox>, approve: bool) -> anyhow::Result<()> {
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
    let model = Arc::new(McpCalling::programming());
    let state = HostState::native_with_wasi(HostStores::in_memory(), capabilities, wasi)
        .with_mcp_broker(broker)
        .with_provider_service(support::host_provider_service(model.clone()))
        .with_script_sandbox(sandbox, ScriptLimits::default());
    let run = run_terminal_with_state(&path, state, None);

    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/model rust/test1\r");
        screen.wait_for(|text| text.contains("model: rust/test1")).await?;
        keys.press(b"/permissions ask\r");
        screen.wait_for(|text| text.contains("permissions: ask")).await?;
        keys.press(b"search the docs in a program\r");
        // The program runs without asking; the MCP call it makes is what the
        // person is asked about, as a direct call would be.
        screen
            .wait_for(|text| text.contains("Allow this MCP tool call?"))
            .await?;
        assert!(
            screen.text().contains("mcp__docs__search (script:"),
            "the prompt names the program's call"
        );
        keys.press(if approve { b"1" } else { b"2" });
        screen.wait_for(|text| text.contains(MCP_DONE)).await?;
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };

    let native = answer_docs_search(&mut owner);

    let Ok((ran, person, (selects, calls))) =
        tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, person, native) }).await
    else {
        anyhow::bail!(
            "the terminal did not come down after Ctrl-D; screen={:?}",
            screen.text()
        );
    };
    person.map_err(|error| anyhow::anyhow!("{error}; screen={:?}", screen.text()))?;
    ran?;
    assert!(selects <= 1, "the program's call selects the tool at most once");
    assert_eq!(
        calls,
        usize::from(approve),
        "the program's call reaches the broker only once the person approves it"
    );
    let result = model
        .last_result
        .lock()
        .expect("recorded result")
        .clone()
        .expect("the model is told how its program ended");
    // A program whose only call the person denied did nothing it was for, so it
    // ends as a failure the turn can count.
    let status = if approve {
        ToolStatus::Success
    } else {
        ToolStatus::Error
    };
    assert_eq!(result.0, status, "{result:?}");
    if approve {
        assert!(result.1.contains("docs result"), "{result:?}");
        assert!(
            result.1.contains("[run_script made 1 call: mcp__docs__search ok"),
            "{result:?}"
        );
    } else {
        assert!(!result.1.contains("docs result"), "{result:?}");
        assert!(result.1.contains("refused"), "{result:?}");
    }
    Ok(())
}

const MCP_DONE: &str = "docs complete";

/// A model that selects the docs search tool, calls it, then finishes, keeping
/// what it was told about the call.
#[derive(Default)]
struct McpCalling {
    steps: std::sync::atomic::AtomicUsize,
    last_result: Mutex<Option<(ToolStatus, String)>>,
    /// Calls the tool from a code-mode program instead of directly.
    program: bool,
}

impl McpCalling {
    fn programming() -> Self {
        Self {
            program: true,
            ..Self::default()
        }
    }

    /// The call whose ending the model is told about.
    fn call_id(&self) -> &'static str {
        if self.program { "script" } else { "dynamic" }
    }
}

#[async_trait]
impl HostProviderBackend for McpCalling {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let step = self.steps.fetch_add(1, Ordering::SeqCst);
        let finished = |completion: ProviderCompletion| -> Result<EventStream, ProviderError> {
            Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                completion,
            )))])))
        };
        let calling = |id: &str, name: &str, arguments: &str| ProviderCompletion {
            tool_calls: vec![ToolCall::local(
                ToolCallId::new(id).expect("call id"),
                ToolName::new(name).expect("tool name"),
                arguments.into(),
            )],
            finish_reason: Some(FinishReason::ToolCalls),
            ..ProviderCompletion::default()
        };
        match step {
            0 => {
                assert!(
                    request.tools.iter().any(|tool| tool.name.as_str() == "mcp_select_tool"),
                    "a terminal with the host's broker offers MCP selection: {:?}; messages={:?}; choice={:?}",
                    request.tools,
                    request.messages,
                    request.tool_choice
                );
                finished(calling("select", "mcp_select_tool", r#"{"name":"mcp__docs__search"}"#))
            }
            1 => {
                assert!(
                    request
                        .selected_dynamic
                        .iter()
                        .any(|tool| tool.name.as_str() == "mcp__docs__search"),
                    "the selected tool is offered on the next step: {:?}",
                    request.selected_dynamic
                );
                if self.program {
                    assert!(
                        request.tools.iter().any(|tool| tool.name.as_str() == "run_script"),
                        "a terminal with a broker and a sandbox offers code mode: {:?}",
                        request.tools
                    );
                    finished(calling(
                        "script",
                        "run_script",
                        r#"{"code":"return await mcp.call('mcp__docs__search', {});"}"#,
                    ))
                } else {
                    finished(calling("dynamic", "mcp__docs__search", "{}"))
                }
            }
            _ => {
                let result = request.messages.iter().rev().find_map(|message| match message {
                    Message::ToolResult {
                        tool_call_id,
                        content,
                        status,
                        ..
                    } if tool_call_id.as_str() == self.call_id() => Some((*status, content.clone())),
                    _ => None,
                });
                *self.last_result.lock().expect("recorded result") = result;
                finished(ProviderCompletion {
                    content: Some(MCP_DONE.into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                })
            }
        }
    }
}

fn selected_tool() -> OwnerSelectedTool {
    OwnerSelectedTool {
        id: SelectionId::new(7),
        info: client::SelectedToolInfo {
            advertised_name: "mcp__docs__search".into(),
            server: client::ServerId { value: "docs".into() },
            definition: tool_page().tools.remove(0),
            runtime_generation: 1,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
            authority_id: 1,
            definition_digest: ContentHash::of(b"docs-search").as_bytes().to_vec(),
        },
        advertisement: client::Advertisement::Selected(client::AdvertisementPayload {
            model_output: r#"{"name":"mcp__docs__search","description":"Search docs","inputSchema":{"type":"object"}}"#
                .into(),
            notice: None,
        }),
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_restores_captured_images_after_reopening_native_disk() -> anyhow::Result<()> {
    image_journey(ImageExit::Completed).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_eof_before_image_finished_preserves_interruption() -> anyhow::Result<()> {
    image_journey(ImageExit::LiteralEof).await
}

async fn image_journey(exit: ImageExit) -> anyhow::Result<()> {
    let path = required_component("trogonai-term.wasm");
    let workspace = ImageWorkspace::create()?;
    let image = trogonai_harness_text::base64::decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==",
    )?;
    std::fs::write(workspace.0.join("picture.png"), &image)?;
    let scope = trogonai_harness_wasmtime_host::StoreScope::isolated(
        trogonai_harness_session::layout::WorkspaceRoot::new(&workspace.0.to_string_lossy()).expect("workspace root"),
    );
    let home = ImageWorkspace::create()?;
    let keys = Keys::default();
    let screen = Screen::default();
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let root = workspace.0.to_string_lossy().into_owned();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(
            trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::WorkspaceInfo {
                root: root.clone(),
                cwd: root,
                home: "/home/trogonai".to_owned(),
                git_available: false,
                ephemeral: false,
                permission:
                    trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
            },
        )
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (release, receive) = tokio::sync::oneshot::channel();
    let mut release = Some(release);
    let trace = Arc::new(ImageTrace::default());
    let provider = Arc::new(ImageAnswering {
        gate: Some(ImageFinishGate {
            receive: Mutex::new(Some(receive)),
            trace: trace.clone(),
        }),
        answer_prefix: "image answer",
        requests: Arc::clone(&requests),
    });
    let provider_weak = Arc::downgrade(&provider);
    let backend = native_image_disk::backend(&home.0, &workspace.0).await?;
    let backend_weak = Arc::downgrade(&backend);
    let (observed, mut milestones) = ObservedSessions::new(backend.clone(), &[0, 1]);
    drop(backend);
    let second_commit = milestones.pop().expect("second commit receiver");
    let first_commit = milestones.pop().expect("first commit receiver");
    let state = HostState::native_with_wasi(
        HostStores::in_memory().with_sessions(observed.clone()),
        capabilities,
        wasi,
    )
    .with_store_scope(scope.clone())
    .with_provider_service(support::host_provider_service(provider));
    let configuration = Some(br#"{"model":"rust/test1"}"#.to_vec());
    let finished = AtomicBool::new(false);
    let run = async {
        let result = run_terminal_with_state(&path, state, configuration).await;
        finished.store(true, Ordering::SeqCst);
        eprintln!("IMAGE_MILESTONE initial-run-returned");
        result
    };
    let mut expected = Vec::new();
    let mut first_receipt = None;
    let mut completed_second = None;
    let mut second_deadline = None;
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/image picture.png\r");
        screen
            .wait_for(|text| text.contains("[Image #1]") || text.contains("this session cannot do that"))
            .await
            .map_err(|error| anyhow::anyhow!("first image attachment: {error}; screen={:?}", screen.text()))?;
        anyhow::ensure!(
            screen.text().contains("[Image #1]"),
            "the built terminal refused the workspace image instead of attaching it"
        );
        std::fs::remove_file(workspace.0.join("picture.png"))?;
        keys.press(b"\r");
        let deadline = tokio::time::Instant::now() + support::HANG_GUARD;
        screen
            .wait_until(deadline, |text| text.contains("image answer 1"))
            .await
            .map_err(|error| anyhow::anyhow!("first image provider answer: {error}; screen={:?}", screen.text()))?;
        let first = committed(first_commit, deadline).await?;
        expected.push(expected_turn(
            &requests.lock().expect("provider requests")[0],
            "image answer 1",
            false,
        )?);
        still_active(&finished, &keys);
        canonical_history(observed.as_ref(), &first, &expected, &image, true, deadline).await?;
        still_active(&finished, &keys);
        eprintln!("IMAGE_MILESTONE first-canonical-completed-input-open");
        first_receipt = Some(first);
        std::fs::write(workspace.0.join("picture.png"), &image)?;
        keys.press(b"/image picture.png\r");
        screen
            .wait_for(|text| text.contains("[Image #2]"))
            .await
            .map_err(|error| anyhow::anyhow!("second image attachment: {error}; screen={:?}", screen.text()))?;
        std::fs::remove_file(workspace.0.join("picture.png"))?;
        keys.press(b" describe this\r");
        let deadline = tokio::time::Instant::now() + support::HANG_GUARD;
        screen
            .wait_until(deadline, |text| text.contains("image answer 2"))
            .await
            .map_err(|error| anyhow::anyhow!("second image provider answer: {error}; screen={:?}", screen.text()))?;
        second_deadline = Some(deadline);
        still_active(&finished, &keys);
        trace.assert_events(&["admitted", "content-yielded"]);
        if exit == ImageExit::Completed {
            trace.record("finished-released");
            release
                .take()
                .expect("Finished release sender")
                .send(())
                .expect("live gated stream");
            let second = committed(second_commit, deadline).await?;
            let first = first_receipt.as_ref().expect("first canonical receipt");
            assert_eq!(second.id, first.id);
            assert_eq!(second.scope, first.scope);
            expected.push(expected_turn(
                &requests.lock().expect("provider requests")[1],
                "image answer 2",
                false,
            )?);
            still_active(&finished, &keys);
            canonical_history(observed.as_ref(), &second, &expected, &image, true, deadline).await?;
            still_active(&finished, &keys);
            eprintln!("IMAGE_MILESTONE second-canonical-completed-input-open");
            completed_second = Some(second);
            keys.press(&[0x04]);
        } else {
            canonical_history(
                observed.as_ref(),
                first_receipt.as_ref().expect("first receipt"),
                &expected,
                &image,
                false,
                deadline,
            )
            .await?;
            still_active(&finished, &keys);
            eprintln!("IMAGE_MILESTONE visible-second-no-canonical-second-input-open");
            keys.close();
            let interrupted = committed(second_commit, deadline).await?;
            completed_second = Some(interrupted);
        }
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("image submission did not finish; screen={:?}", screen.text()))?
        .map_err(|error| anyhow::anyhow!("capture guest: {error}; screen={:?}", screen.text()))?;

    assert!(finished.load(Ordering::SeqCst));
    if exit == ImageExit::Completed {
        trace.assert_events(&[
            "admitted",
            "content-yielded",
            "finished-released",
            "finished-yielded",
            "stream-dropped",
        ]);
    } else {
        trace.assert_events(&["admitted", "content-yielded", "stream-dropped"]);
        assert!(release.is_some(), "Finished stayed gated through run termination");
        assert!(
            keys.state.zero_byte_reads.load(Ordering::SeqCst) > 0,
            "literal EOF requires a nonempty read buffer with zero bytes returned"
        );
        expected.push(expected_turn(
            &requests.lock().expect("provider requests")[1],
            "image answer 2",
            true,
        )?);
    }
    if exit != ImageExit::Completed {
        canonical_history(
            observed.as_ref(),
            completed_second.as_ref().expect("interrupted commit"),
            &expected,
            &image,
            true,
            second_deadline.expect("second stage deadline"),
        )
        .await?;
        eprintln!("IMAGE_MILESTONE interrupted-canonical-after-exit");
    }
    // Release observation ownership before the original weak lifetime assertions.
    drop(observed);
    drop(release);
    assert!(backend_weak.upgrade().is_none(), "first backend must be dropped");
    assert!(provider_weak.upgrade().is_none(), "first provider must be dropped");
    let original = std::mem::take(&mut *requests.lock().expect("provider requests"));
    drop(requests);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let keys = Keys::default();
    let screen = Screen::default();
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let root = workspace.0.to_string_lossy().into_owned();
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(
            trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::WorkspaceInfo {
                root: root.clone(),
                cwd: root,
                home: "/home/trogonai".to_owned(),
                git_available: false,
                ephemeral: false,
                permission:
                    trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
            },
        )
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let reopened_backend = native_image_disk::backend(&home.0, &workspace.0).await?;
    let sessions = reopened_backend
        .session_list(&scope)
        .await
        .map_err(|error| anyhow::anyhow!("host fixture image-session inventory: {error:?}"))?;
    anyhow::ensure!(sessions.len() == 1, "one known image session to resume");
    let resumed_root = trogonai_harness_types::SessionId::new(sessions[0].id.clone())?;
    let (reopened_observed, mut milestones) = ObservedSessions::new(reopened_backend, &[2]);
    let reopened_commit = milestones.pop().expect("reopened commit receiver");
    let state = HostState::native_with_wasi(
        HostStores::in_memory().with_sessions(reopened_observed.clone()),
        capabilities,
        wasi,
    )
    .with_store_scope(scope.new_session())
    .with_provider_service(support::host_provider_service(Arc::new(ImageAnswering {
        gate: None,
        answer_prefix: "reopened answer",
        requests: requests.clone(),
    })));
    state.admit_session_root(resumed_root)?;
    let reopened_finished = AtomicBool::new(false);
    let run = async {
        let result = run_terminal_with_state(
            &path,
            state,
            Some(br#"{"resume":"last","model":"rust/test1"}"#.to_vec()),
        )
        .await;
        reopened_finished.store(true, Ordering::SeqCst);
        eprintln!("IMAGE_MILESTONE reopened-run-returned");
        result
    };
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"question after reopen\r");
        let deadline = tokio::time::Instant::now() + support::HANG_GUARD;
        screen
            .wait_until(deadline, |text| text.contains("reopened answer 1"))
            .await?;
        let receipt = committed(reopened_commit, deadline).await?;
        assert_eq!(receipt.id, completed_second.as_ref().expect("second commit").id);
        expected.push(expected_turn(
            &requests.lock().expect("fresh provider requests")[0],
            "reopened answer 1",
            false,
        )?);
        still_active(&reopened_finished, &keys);
        canonical_history(reopened_observed.as_ref(), &receipt, &expected, &image, true, deadline).await?;
        still_active(&reopened_finished, &keys);
        eprintln!("IMAGE_MILESTONE reopened-canonical-completed-input-open");
        keys.press(&[0x04]);
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, person) })
        .await?
        .map_err(|error| anyhow::anyhow!("resumed guest: {error}; screen={:?}", screen.text()))?;
    drop(reopened_observed);
    {
        let restored = requests.lock().expect("fresh provider requests");
        assert_eq!(restored.len(), 1);
        let conversation = |request: &ProviderRequest| {
            request
                .messages
                .iter()
                .filter(|message| message.role() != trogonai_harness_types::Role::System)
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut expected = conversation(&original[1]);
        for message in &mut expected {
            if let trogonai_harness_types::Message::User { images, .. } = message {
                for image in images {
                    let leaf = trogonai_harness_session::SnapshotLeaf::of(image)?;
                    image.snapshot_path = Some(format!("images/{}", leaf.as_str()));
                }
            }
        }
        if exit == ImageExit::LiteralEof {
            expected.push(trogonai_harness_types::Message::assistant(
                Some("image answer 2\n\nThe previous response ended before completion.".into()),
                Vec::new(),
            ));
            expected.push(trogonai_harness_types::Message::user(
                trogonai_harness_session::turn::INTERRUPTED_TURN_CONTEXT,
            ));
        } else {
            expected.push(trogonai_harness_types::Message::assistant(
                Some("image answer 2".into()),
                Vec::new(),
            ));
        }
        expected.push(trogonai_harness_types::Message::user("question after reopen"));
        assert_eq!(conversation(&restored[0]), expected);
        let mut restored_count = 0;
        for (position, message) in restored[0].messages.iter().enumerate() {
            if let trogonai_harness_types::Message::User { images, .. } = message {
                let snapshots = restored[0].images.for_message(position);
                assert_eq!(snapshots.len(), images.len());
                for (snapshot, attachment) in snapshots.iter().zip(images) {
                    assert_eq!(snapshot.bytes(), image);
                    assert_eq!(snapshot.media_type(), "image/png");
                    assert_eq!(
                        attachment.snapshot_sha256.as_deref(),
                        Some(trogonai_harness_types::ContentHash::of(&image).to_string().as_str())
                    );
                    restored_count += 1;
                }
            }
        }
        assert_eq!(restored_count, 2);
    }
    let requests = original;

    assert_eq!(requests.len(), 2);
    for (index, request) in requests.iter().enumerate() {
        assert_eq!(request.model.as_str(), "rust/test1");
        let (message_index, message) = request
            .messages
            .iter()
            .enumerate()
            .rev()
            .find(|(_, message)| message.role() == trogonai_harness_types::Role::User)
            .expect("the submitted image belongs to its user message");
        let snapshots = request.images.for_message(message_index);
        assert_eq!(snapshots.len(), 1, "the accepted image must reach the provider");
        assert_eq!(snapshots[0].bytes(), image);
        assert_eq!(snapshots[0].media_type(), "image/png");
        let trogonai_harness_types::Message::User { content, images } = message else {
            panic!("the submitted image belongs to its user message");
        };
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].id, index + 1);
        assert_eq!(
            images[0].snapshot_sha256.as_deref(),
            Some(trogonai_harness_types::ContentHash::of(&image).to_string().as_str())
        );
        assert!(content.contains(&format!("[Image #{}]", index + 1)));
        for (position, message) in request.messages.iter().enumerate() {
            if let trogonai_harness_types::Message::User { images, .. } = message {
                assert_eq!(request.images.for_message(position).len(), images.len());
                for snapshot in request.images.for_message(position) {
                    assert_eq!(snapshot.bytes(), image, "historical image bytes remain available");
                }
            }
        }
    }
    let backend = native_image_disk::backend(&home.0, &workspace.0).await?;
    let sessions = backend
        .session_list(&scope)
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    assert_eq!(sessions.len(), 1);
    let id = sessions[0].id.clone();
    let loaded = backend
        .session_load(&scope, id.clone())
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?
        .expect("stored guest turn");
    let (durable, images, notices) = decode_session_envelope(std::str::from_utf8(&loaded.value)?);
    assert!(notices.is_empty());
    assert_eq!(images.len(), 1);
    let hashes = images.keys().cloned().collect::<Vec<_>>();
    let tombstone = encode_session_envelope(&durable, &Default::default(), &hashes).into_bytes();
    let winner = backend
        .session_commit(&scope, id.clone(), tombstone, Some(loaded.revision.clone()))
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    assert_eq!(
        backend
            .session_commit(&scope, id.clone(), loaded.value, Some(loaded.revision))
            .await,
        Err(SessionError::RevisionConflict)
    );
    drop(backend);
    let backend = native_image_disk::backend(&home.0, &workspace.0).await?;
    let loaded = backend
        .session_load(&scope, id)
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?
        .expect("tombstoned guest turn");
    assert_eq!(loaded.revision, winner);
    let (_, images, notices) = decode_session_envelope(std::str::from_utf8(&loaded.value)?);
    assert!(
        images.is_empty(),
        "leftover native snapshots cannot resurrect dropped bytes"
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, hashes[0]);
    Ok(())
}

struct ImageWorkspace(std::path::PathBuf);

impl ImageWorkspace {
    fn create() -> anyhow::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "trogonai-terminal-image-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
}

impl Drop for ImageWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ImageAnswering {
    gate: Option<ImageFinishGate>,
    answer_prefix: &'static str,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
}

#[async_trait]
impl HostProviderBackend for ImageAnswering {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn model_catalog(&self) -> Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, ProviderError> {
        Ok(vec![trogonai_harness_gateway::model_catalog::CatalogEntry {
            id: ModelId::new("rust/test1").expect("model"),
            name: None,
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: false,
            has_reasoning: false,
            reasoning_efforts: Vec::new(),
            supports_fast_mode: false,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            has_vision: true,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 100_000,
            max_tokens: 4096,
            web_search_price: None,
        }])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let mut requests = self.requests.lock().expect("provider requests");
        requests.push(request);
        let answer = format!("{} {}", self.answer_prefix, requests.len());
        if requests.len() == 2
            && let Some(gate) = &self.gate
        {
            gate.trace.record("admitted");
            let release = gate
                .receive
                .lock()
                .expect("Finished receiver")
                .take()
                .expect("one gated second turn");
            return Ok(Box::pin(ControlledImageStream {
                answer: Some(answer),
                release,
                finished: false,
                trace: gate.trace.clone(),
            }));
        }
        Ok(Box::pin(stream::iter([
            Ok(StreamEvent::Content(answer)),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

#[async_trait]
impl HostProviderBackend for Answering {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        assert_eq!(request.model.as_str(), "rust/test1");
        assert!(
            request.tools.iter().all(|tool| !tool.name.as_str().starts_with("mcp_")),
            "a host with no MCP broker gets no MCP tools offered: {:?}",
            request.tools
        );
        let prompt = request
            .messages
            .last()
            .and_then(|message| message.content())
            .unwrap_or_default();
        assert_eq!(prompt, "hello");
        Ok(Box::pin(stream::iter([
            Ok(StreamEvent::Content("settled answer".to_owned())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("settled answer".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                usage: ProviderUsage {
                    input_tokens: Some(1),
                    output_tokens: Some(2),
                    ..ProviderUsage::default()
                },
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

fn capacity(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("non-zero capacity")
}

fn request_name(request: &BrokerRequest) -> &'static str {
    match request {
        BrokerRequest::Configured => "configured",
        BrokerRequest::ListTools { .. } => "list-tools",
        BrokerRequest::SearchTools { .. } => "search-tools",
        BrokerRequest::SelectTool { .. } => "select-tool",
        BrokerRequest::Validate { .. } => "validate",
        BrokerRequest::Call { .. } => "call",
        BrokerRequest::Feature { .. } => "feature",
        BrokerRequest::Watch { .. } => "watch",
        BrokerRequest::Respond { .. } => "respond",
    }
}

fn configured_server() -> client::ConfiguredServer {
    client::ConfiguredServer {
        id: client::ServerId { value: "docs".into() },
        state: client::ServerState::Ready,
        authentication: client::AuthenticationState::Ready,
        info: None,
        capabilities: types::Capabilities {
            tools: true,
            resources: false,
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

fn tool_page() -> types::ToolPage {
    types::ToolPage {
        tools: vec![types::McpTool {
            name: "search".into(),
            title: None,
            description: "Search docs".into(),
            input_schema_json: r#"{"type":"object"}"#.into(),
            output_schema_json: None,
            icons_json: None,
            annotations_json: None,
            metadata_json: None,
        }],
        next_cursor: None,
    }
}

/// What a person types, delivered to the guest as its terminal stdin.
#[derive(Clone, Default)]
struct Keys {
    state: Arc<KeysState>,
}

#[derive(Default)]
struct KeysState {
    bytes: Mutex<VecDeque<u8>>,
    closed: AtomicBool,
    zero_byte_reads: std::sync::atomic::AtomicUsize,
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

    fn close(&self) {
        self.state.closed.store(true, Ordering::SeqCst);
        self.state.waker.wake();
    }

    fn readable(&self) -> bool {
        self.pending() || self.state.closed.load(Ordering::SeqCst)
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
        if read(buffer) > 0 {
            return Poll::Ready(Ok(()));
        }
        if self.state.closed.load(Ordering::SeqCst) {
            if buffer.remaining() > 0 {
                self.state.zero_byte_reads.fetch_add(1, Ordering::SeqCst);
            }
            return Poll::Ready(Ok(()));
        }
        self.state.waker.register(context.waker());
        if read(buffer) > 0 {
            Poll::Ready(Ok(()))
        } else if self.state.closed.load(Ordering::SeqCst) {
            if buffer.remaining() > 0 {
                self.state.zero_byte_reads.fetch_add(1, Ordering::SeqCst);
            }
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

    async fn wait_for(&self, ready: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        self.wait_until(tokio::time::Instant::now() + support::HANG_GUARD, ready)
            .await
    }

    async fn wait_until(&self, deadline: tokio::time::Instant, ready: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        tokio::time::timeout_at(deadline, async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if ready(&self.text()) {
                    break;
                }
                changed.await;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageExit {
    LiteralEof,
    Completed,
}

struct CommitReceipt {
    scope: StoreScope,
    id: String,
    revision: Vec<u8>,
    index: usize,
    turn: HistoryTurn,
}

type CommitSignal = tokio::sync::oneshot::Receiver<Result<CommitReceipt, String>>;

struct CommitWatch {
    index: usize,
    signal: tokio::sync::oneshot::Sender<Result<CommitReceipt, String>>,
}

struct ObservedSessions {
    inner: Arc<dyn SessionBackend>,
    watches: Mutex<Vec<CommitWatch>>,
}

impl ObservedSessions {
    fn new(inner: Arc<dyn SessionBackend>, indices: &[usize]) -> (Arc<Self>, Vec<CommitSignal>) {
        let mut watches = Vec::new();
        let mut signals = Vec::new();
        for &index in indices {
            let (signal, receive) = tokio::sync::oneshot::channel();
            watches.push(CommitWatch { index, signal });
            signals.push(receive);
        }
        (
            Arc::new(Self {
                inner,
                watches: Mutex::new(watches),
            }),
            signals,
        )
    }

    fn observe(
        &self,
        scope: StoreScope,
        id: String,
        value: &[u8],
        result: &Result<Vec<u8>, session_store::SessionError>,
    ) {
        let observation = (|| -> anyhow::Result<_> {
            let revision = result.as_ref().map_err(|e| anyhow::anyhow!("inner commit: {e:?}"))?;
            let (durable, _, notices) = decode_session_envelope(std::str::from_utf8(value)?);
            anyhow::ensure!(notices.is_empty(), "commit image notices: {notices:?}");
            let state = decode_state(
                &durable,
                DecodeLimits {
                    max_value_bytes: trogonai_harness_session::store_types::MAX_SESSION_BYTES,
                    ..DecodeLimits::default()
                },
            )?;
            anyhow::ensure!(state.id.as_str() == id, "commit session identity changed");
            Ok((state, revision))
        })();
        let mut watches = self.watches.lock().expect("commit watches");
        for position in (0..watches.len()).rev() {
            let ready = match &observation {
                Ok((state, _)) => state.history.turns().get(watches[position].index).is_some(),
                Err(_) => true,
            };
            if ready {
                let watch = watches.remove(position);
                let receipt = match &observation {
                    Ok((state, revision))
                        if matches!(
                            state.history.turns()[watch.index],
                            HistoryTurn::Assistant(_) | HistoryTurn::Interrupted(_)
                        ) =>
                    {
                        Ok(CommitReceipt {
                            scope: scope.clone(),
                            id: id.clone(),
                            revision: (*revision).clone(),
                            index: watch.index,
                            turn: state.history.turns()[watch.index].clone(),
                        })
                    }
                    Ok(_) => Err("a checkpoint or summary is not a terminal turn".to_owned()),
                    Err(error) => Err(format!("{error:#}")),
                };
                let _ = watch.signal.send(receipt);
            }
        }
    }
}

impl SessionBackend for ObservedSessions {
    fn requires_root_admission(&self) -> bool {
        self.inner.requires_root_admission()
    }

    fn session_load(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<store_types::VersionedBytes>, session_store::SessionError>> {
        self.inner.session_load(scope, id)
    }

    fn session_commit(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, session_store::SessionError>> {
        let observed_scope = scope.clone();
        let observed_id = id.clone();
        let observed_value = value.clone();
        let commit = self.inner.session_commit(scope, id, value, expected_revision);
        Box::pin(async move {
            let result = commit.await;
            self.observe(observed_scope, observed_id, &observed_value, &result);
            result
        })
    }

    fn session_list(
        &self,
        scope: &StoreScope,
    ) -> StorageFuture<'_, Result<Vec<session_store::SessionMetadata>, session_store::SessionError>> {
        self.inner.session_list(scope)
    }

    fn session_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        self.inner.session_remove(scope, id)
    }
}

async fn committed(signal: CommitSignal, deadline: tokio::time::Instant) -> anyhow::Result<CommitReceipt> {
    let event = tokio::time::timeout_at(deadline, signal)
        .await
        .map_err(|_| anyhow::anyhow!("public commit milestone deadline"))?
        .map_err(|_| anyhow::anyhow!("public commit observer dropped without a milestone"))?;
    event.map_err(|error| anyhow::anyhow!(error))
}

fn expected_turn(request: &ProviderRequest, answer: &str, interrupted: bool) -> anyhow::Result<HistoryTurn> {
    let (content, images) = request
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            trogonai_harness_types::Message::User { content, images } => Some((content, images)),
            _ => None,
        })
        .expect("provider user turn");
    let mut images = images.clone();
    for image in &mut images {
        let leaf = trogonai_harness_session::SnapshotLeaf::of(image)?;
        image.snapshot_path = Some(format!("images/{}", leaf.as_str()));
    }
    let user = trogonai_harness_types::UserTurn::new(content.clone()).with_images(images);
    Ok(if interrupted {
        let mut turn = InterruptedHistoryTurn::cancelled(user);
        turn.assistant = Some(answer.to_owned());
        HistoryTurn::Interrupted(Box::new(turn))
    } else {
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(user, answer)))
    })
}

async fn canonical_history(
    backend: &dyn SessionBackend,
    receipt: &CommitReceipt,
    expected: &[HistoryTurn],
    image: &[u8],
    exact_revision: bool,
    deadline: tokio::time::Instant,
) -> anyhow::Result<()> {
    let loaded = tokio::time::timeout_at(deadline, backend.session_load(&receipt.scope, receipt.id.clone()))
        .await?
        .map_err(|error| anyhow::anyhow!("canonical load: {error:?}"))?
        .expect("committed canonical session");
    if exact_revision {
        assert_eq!(loaded.revision, receipt.revision, "canonical commit revision");
    }
    let (durable, images, notices) = decode_session_envelope(std::str::from_utf8(&loaded.value)?);
    assert!(notices.is_empty(), "canonical image notices: {notices:?}");
    let state = decode_state(
        &durable,
        DecodeLimits {
            max_value_bytes: trogonai_harness_session::store_types::MAX_SESSION_BYTES,
            ..DecodeLimits::default()
        },
    )?;
    assert_eq!(state.id.as_str(), receipt.id);
    assert_eq!(state.workspace_root, *receipt.scope.workspace());
    assert_eq!(state.history.context_start(), 0);
    assert_eq!(state.history.turns(), expected);
    assert_eq!(state.history.turns().get(receipt.index), Some(&receipt.turn));
    anyhow::ensure!(
        matches!(receipt.turn, HistoryTurn::Assistant(_) | HistoryTurn::Interrupted(_)),
        "a checkpoint or summary is not a terminal turn"
    );
    assert_eq!(images.len(), 1);
    let hash = trogonai_harness_types::ContentHash::of(image).to_string();
    assert_eq!(images.get(&hash).map(Vec::as_slice), Some(image));
    for attachment in state
        .history
        .turns()
        .iter()
        .filter_map(HistoryTurn::user)
        .flat_map(|user| &user.images)
    {
        assert_eq!(attachment.media_type, "image/png");
        assert_eq!(attachment.snapshot_sha256.as_deref(), Some(hash.as_str()));
        let leaf = trogonai_harness_session::SnapshotLeaf::of(attachment)?;
        assert_eq!(
            attachment.snapshot_path.as_deref(),
            Some(format!("images/{}", leaf.as_str()).as_str())
        );
    }
    Ok(())
}

fn still_active(finished: &AtomicBool, keys: &Keys) {
    assert!(
        !finished.load(Ordering::SeqCst),
        "run returned before canonical completion observation"
    );
    assert!(
        !keys.state.closed.load(Ordering::SeqCst),
        "input closed before canonical completion observation"
    );
    assert!(!keys.pending(), "input must be drained at the completion boundary");
}

#[derive(Default)]
struct ImageTrace(Mutex<Vec<&'static str>>);

impl ImageTrace {
    fn record(&self, event: &'static str) {
        let mut events = self.0.lock().expect("image trace");
        assert!(events.len() < 16, "bounded image milestones");
        events.push(event);
        drop(events);
        eprintln!("IMAGE_MILESTONE {event}");
    }

    fn assert_events(&self, expected: &[&'static str]) {
        assert_eq!(&*self.0.lock().expect("image trace"), expected);
    }
}

struct ImageFinishGate {
    receive: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    trace: Arc<ImageTrace>,
}

struct ControlledImageStream {
    answer: Option<String>,
    release: tokio::sync::oneshot::Receiver<()>,
    finished: bool,
    trace: Arc<ImageTrace>,
}

impl futures_util::Stream for ControlledImageStream {
    type Item = Result<StreamEvent, ProviderError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(answer) = self.answer.take() {
            self.trace.record("content-yielded");
            return Poll::Ready(Some(Ok(StreamEvent::Content(answer))));
        }
        if self.finished {
            return Poll::Ready(None);
        }
        match std::future::Future::poll(Pin::new(&mut self.release), context) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(_)) => panic!("Finished gate sender dropped without release"),
            Poll::Ready(Ok(())) => {
                self.finished = true;
                self.trace.record("finished-yielded");
                Poll::Ready(Some(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    finish_reason: Some(FinishReason::Stop),
                    ..ProviderCompletion::default()
                })))))
            }
        }
    }
}

impl Drop for ControlledImageStream {
    fn drop(&mut self) {
        self.trace.record("stream-dropped");
    }
}
