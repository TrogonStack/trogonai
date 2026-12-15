//! Public built guest terminal tool and human-response journeys.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;
#[path = "support/terminal_tools_ui.rs"]
mod terminal_tools_ui;

use async_trait::async_trait;
use futures_util::stream;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use terminal_tools_ui::{Keys, Screen, ScriptedTerminal};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_types::{
    FinishReason, Message, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, run_terminal_with_state,
};
use wasmtime_wasi::WasiCtx;

const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy)]
enum Journey {
    Read,
    Write,
    WriteNested,
    Edit,
    DenyWrite,
    CancelWrite,
    StaleWrite,
    Deny,
    Cancel,
    Question,
    DeclineQuestion,
    CancelQuestion,
}

struct Provider {
    journey: Journey,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
}

#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let mut requests = self.requests.lock().unwrap();
        requests.push(request);
        let completion = if requests.len() == 1 {
            let (name, arguments) = match self.journey {
                Journey::Read | Journey::Deny | Journey::Cancel => {
                    ("read_file", serde_json::json!({"path":"control.txt"}))
                }
                Journey::Write | Journey::DenyWrite | Journey::CancelWrite | Journey::StaleWrite => (
                    "write_file",
                    serde_json::json!({"path":"result.txt","content":"TERMINAL_REAL_WRITE\0\u{1b}\r\n"}),
                ),
                Journey::Edit => (
                    "edit_file",
                    serde_json::json!({"path":"control.txt","old_string":"REAL_READ","new_string":"REAL_EDIT\0\u{1b}\r\n"}),
                ),
                Journey::WriteNested => (
                    "write_file",
                    serde_json::json!({"path":"new/parent/result.txt","content":"TERMINAL_REAL_WRITE"}),
                ),
                Journey::Question | Journey::DeclineQuestion | Journey::CancelQuestion => (
                    "ask_user_question",
                    serde_json::json!({"questions":[{"question":"Which output?","options":[{"label":"Brief"},{"label":"Detailed"}]}]}),
                ),
            };
            assert!(
                requests[0].tools.iter().any(|tool| tool.name.as_str() == name),
                "terminal must advertise the real tool"
            );
            ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("terminal-call").unwrap(),
                    ToolName::new(name).unwrap(),
                    arguments.to_string(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            }
        } else {
            assert_eq!(requests.len(), 2, "no replay of tool effects");
            let (content, status) = requests[1]
                .messages
                .iter()
                .find_map(|message| match message {
                    Message::ToolResult {
                        tool_call_id,
                        content,
                        status,
                        ..
                    } if tool_call_id.as_str() == "terminal-call" => Some((content, status)),
                    _ => None,
                })
                .expect("real result reaches provider");
            match self.journey {
                Journey::Read => {
                    assert_eq!(*status, ToolStatus::Success);
                    assert!(content.contains("TERMINAL_REAL_READ"));
                }
                Journey::Write | Journey::WriteNested | Journey::Edit => {
                    assert_eq!(*status, ToolStatus::Success, "{content}");
                }
                Journey::Deny | Journey::DenyWrite => {
                    assert_eq!(*status, ToolStatus::Denied);
                    assert!(
                        !content.contains("TERMINAL_REAL_READ"),
                        "denial must not disclose the file"
                    );
                }
                Journey::StaleWrite => {
                    assert_eq!(*status, ToolStatus::Error);
                    assert!(content.contains("not applied"));
                }
                Journey::Question => {
                    assert_eq!(*status, ToolStatus::Success);
                    assert!(content.contains("Detailed"));
                }
                Journey::DeclineQuestion => assert!(content.contains("user cancelled")),
                Journey::Cancel | Journey::CancelWrite | Journey::CancelQuestion => {
                    panic!("cancelled turn must not ask the provider again")
                }
            }
            ProviderCompletion {
                content: Some("TERMINAL_TOOL_FINISHED".into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            }
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }
}

fn journey_workspace(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new().prefix(prefix).tempdir()
}

#[test]
fn same_stamp_journeys_do_not_share_files() -> anyhow::Result<()> {
    let name = format!("trogonai-terminal-tools-isolation-{}-7", std::process::id());
    let first = journey_workspace(&name)?;
    let second = journey_workspace(&name)?;
    std::fs::write(first.path().join("result.txt"), "OTHER_JOURNEY")?;
    assert!(
        !second.path().join("result.txt").exists(),
        "another journey must not supply this journey's result"
    );
    Ok(())
}

#[test]
fn dropping_a_journey_preserves_another_with_the_same_stamp() -> anyhow::Result<()> {
    let name = format!("trogonai-terminal-tools-cleanup-{}-7", std::process::id());
    let first = journey_workspace(&name)?;
    let second = journey_workspace(&name)?;
    let marker = second.path().join("marker");
    std::fs::write(&marker, "STILL_OWNED")?;
    drop(first);
    assert_eq!(std::fs::read_to_string(marker)?, "STILL_OWNED");
    Ok(())
}

async fn journey(journey: Journey) -> anyhow::Result<()> {
    let _admission = terminal_tools_ui::terminal_journey_permit().await;
    let path = support::required_component("trogonai-term.wasm").expect("built terminal required");
    let workspace = journey_workspace(&format!(
        "trogonai-terminal-tools-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ))?;
    let root = workspace.path().canonicalize()?;
    std::fs::write(root.join("control.txt"), "TERMINAL_REAL_READ")?;
    if matches!(journey, Journey::StaleWrite) {
        std::fs::write(root.join("result.txt"), "PREIMAGE")?;
    }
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
        support::host_provider_service(Arc::new(Provider {
            journey,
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
        keys.press(b"perform the terminal journey\r");
        if matches!(
            journey,
            Journey::Question | Journey::DeclineQuestion | Journey::CancelQuestion
        ) {
            screen.wait_for(|text| text.contains("Which output?")).await?;
            assert!(!root.join("result.txt").exists());
            assert_eq!(
                requests.lock().unwrap().len(),
                1,
                "the provider waits for the question response"
            );
            if matches!(journey, Journey::Question) {
                keys.press(b"2");
            } else if matches!(journey, Journey::CancelQuestion) {
                keys.press(&[3]);
            } else {
                keys.press(&[0x1b]);
            }
        } else {
            let file_mutation = matches!(
                journey,
                Journey::Write
                    | Journey::WriteNested
                    | Journey::Edit
                    | Journey::DenyWrite
                    | Journey::CancelWrite
                    | Journey::StaleWrite
            );
            screen
                .wait_for(|text| {
                    if file_mutation {
                        text.contains("Apply this change?")
                            && text.contains("Apply once")
                            && text.contains("Don't apply")
                    } else {
                        text.contains("1. Confirm")
                    }
                })
                .await?;
            if matches!(journey, Journey::StaleWrite) {
                assert_eq!(std::fs::read(root.join("result.txt"))?, b"PREIMAGE");
                std::fs::write(root.join("result.txt"), "CONCURRENT_CHANGE")?;
            } else {
                assert!(!root.join("result.txt").exists(), "no write before approval");
            }
            assert_eq!(std::fs::read(root.join("control.txt"))?, b"TERMINAL_REAL_READ");
            assert!(!root.join("new").exists(), "no parent creation before approval");
            assert_eq!(requests.lock().unwrap().len(), 1, "provider waits for the human");
            match journey {
                Journey::Deny => keys.press(b"2"),
                Journey::DenyWrite => keys.press(b"2"),
                Journey::Cancel | Journey::CancelWrite => keys.press(&[3]),
                _ => keys.press(b"1"),
            }
        }
        if matches!(
            journey,
            Journey::Cancel | Journey::CancelWrite | Journey::CancelQuestion
        ) {
            screen.wait_for(|text| text.contains("cancelled")).await?;
        } else {
            screen.wait_for(|text| text.contains("TERMINAL_TOOL_FINISHED")).await?;
        }
        if matches!(journey, Journey::Write) {
            assert_eq!(
                std::fs::read_to_string(root.join("result.txt"))?,
                "TERMINAL_REAL_WRITE\0\u{1b}\r\n"
            );
        } else if matches!(journey, Journey::StaleWrite) {
            assert_eq!(std::fs::read(root.join("result.txt"))?, b"CONCURRENT_CHANGE");
        } else {
            assert!(!root.join("result.txt").exists());
        }
        if matches!(journey, Journey::Deny | Journey::Cancel) {
            assert!(
                !screen.text().contains("TERMINAL_REAL_READ"),
                "unapproved read must not reach the terminal"
            );
        }
        if matches!(journey, Journey::WriteNested) {
            assert_eq!(
                std::fs::read_to_string(root.join("new/parent/result.txt"))?,
                "TERMINAL_REAL_WRITE"
            );
        } else {
            assert!(!root.join("new").exists());
        }
        assert_eq!(
            std::fs::read_to_string(root.join("control.txt"))?,
            if matches!(journey, Journey::Edit) {
                "TERMINAL_REAL_EDIT\0\u{1b}\r\n"
            } else {
                "TERMINAL_REAL_READ"
            }
        );
        keys.press(&[4]);
        Ok::<(), anyhow::Error>(())
    };
    let (ran, person) = tokio::time::timeout(WAIT * 2, async { tokio::join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("terminal journey timed out: {}", screen.text()))?;
    person.map_err(|error| anyhow::anyhow!("{error}: {}", screen.text()))?;
    ran?;
    assert_eq!(
        requests.lock().unwrap().len(),
        if matches!(
            journey,
            Journey::Cancel | Journey::CancelWrite | Journey::CancelQuestion
        ) {
            1
        } else {
            2
        }
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_reads_only_after_approval() -> anyhow::Result<()> {
    journey(Journey::Read).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_writes_exactly_the_approved_content() -> anyhow::Result<()> {
    journey(Journey::Write).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_creates_only_the_approved_missing_parent_chain() -> anyhow::Result<()> {
    journey(Journey::WriteNested).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_routes_denial_without_writing() -> anyhow::Result<()> {
    journey(Journey::Deny).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_cancels_pending_approval_without_effects() -> anyhow::Result<()> {
    journey(Journey::Cancel).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_routes_the_selected_question_answer() -> anyhow::Result<()> {
    journey(Journey::Question).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_declines_a_question_without_cancelling_the_turn() -> anyhow::Result<()> {
    journey(Journey::DeclineQuestion).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_cancels_a_pending_question_without_another_provider_request() -> anyhow::Result<()> {
    journey(Journey::CancelQuestion).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_edits_only_the_approved_occurrence_and_preserves_control_bytes() -> anyhow::Result<()> {
    journey(Journey::Edit).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_denies_a_staged_write_without_effects() -> anyhow::Result<()> {
    journey(Journey::DenyWrite).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_cancels_a_staged_write_without_effects() -> anyhow::Result<()> {
    journey(Journey::CancelWrite).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn built_terminal_refuses_a_write_when_its_preimage_changes_during_approval() -> anyhow::Result<()> {
    journey(Journey::StaleWrite).await
}
