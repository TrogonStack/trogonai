//! Child ownership and host-reviewed approval journeys for the built terminal.
use super::{native_image_disk, support, terminal_artifact, terminal_tools_ui};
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
    HostProviderBackend, HostStores, NativeCapabilityOptions, SessionBackend, StoreScope, run_terminal_with_state,
};

#[derive(Clone, Copy)]
enum Answer {
    Once,
    Always,
    Deny,
    Cancel,
    Quit,
}
struct Provider {
    answer: Answer,
    path: String,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
    backend: Arc<trogonai_harness_wasmtime_host::NativeSessionBackend>,
    scope: StoreScope,
    root_identity: Arc<Mutex<Option<trogonai_harness_types::SessionId>>>,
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
        if matches!(self.answer, Answer::Always) && self.requests.lock().unwrap().len() == 2 {
            let parent = self
                .root_identity
                .lock()
                .unwrap()
                .clone()
                .expect("reviewed canonical root");
            let tree = self
                .backend
                .authority_open(&self.scope, parent.as_str().to_owned())
                .await
                .expect("canonical authority scope");
            let bytes = self
                .backend
                .authority_read(
                    &self.scope,
                    parent.as_str().to_owned(),
                    tree,
                    parent.as_str().to_owned(),
                    false,
                )
                .await
                .expect("canonical root ledger read")
                .expect("Always persisted before child wake");
            let ledger = trogonai_harness_subagent::communication_store::decode_transport(&bytes, &parent)
                .expect("canonical authority ledger");
            eprintln!("canonical Always grants before repeat: {:?}", ledger.authority_grants());
            assert_eq!(ledger.authority_grants().grants().len(), 1);
            assert_eq!(
                ledger.authority_grants().grants()[0].target_matching,
                trogonai_harness_contracts::permission::SessionGrantTargetMatching::Literal
            );
            assert!(
                ledger
                    .authority_grants()
                    .allows(&ToolName::new("read_file").unwrap(), &self.path),
                "trusted Always grant is durably effective before the next child action"
            );
        }
        let mut requests = self.requests.lock().unwrap();
        requests.push(request);
        let completion = match requests.len() {
            1 => ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("sensitive-child").unwrap(),
                    ToolName::new("subagent").unwrap(),
                    serde_json::json!({"request":{"action":"run","task":"read the approval control"}}).to_string(),
                )],
                finish_reason: Some(FinishReason::ToolCalls),
                ..Default::default()
            },
            2 => {
                assert!(!requests[1].messages.iter().any(|message| matches!(message, Message::ToolResult { tool_call_id, .. } if tool_call_id.as_str() == "sensitive-child")), "child must execute before parent continuation");
                ProviderCompletion {
                    tool_calls: vec![ToolCall::local(
                        ToolCallId::new("child-read").unwrap(),
                        ToolName::new("read_file").unwrap(),
                        serde_json::json!({"path":self.path}).to_string(),
                    )],
                    finish_reason: Some(FinishReason::ToolCalls),
                    ..Default::default()
                }
            }
            3 => {
                assert!(
                    !matches!(self.answer, Answer::Cancel | Answer::Quit),
                    "cancelled child must not request its provider again"
                );
                let results: Vec<_> = requests[2]
                    .messages
                    .iter()
                    .filter_map(|message| match message {
                        Message::ToolResult {
                            tool_call_id,
                            content,
                            status,
                            ..
                        } if tool_call_id.as_str() == "child-read" => Some((content, status)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(results.len(), 1, "one exact admitted child completion");
                if matches!(self.answer, Answer::Deny) {
                    assert_ne!(*results[0].1, ToolStatus::Success);
                    assert!(!results[0].0.contains("TERMINAL_APPROVED_CHILD_READ"));
                } else {
                    assert_eq!(*results[0].1, ToolStatus::Success);
                    assert!(
                        results[0].0.contains("TERMINAL_APPROVED_CHILD_READ"),
                        "Allow/Always must execute the exact admitted operation: {}",
                        results[0].0
                    );
                }
                if matches!(self.answer, Answer::Always) {
                    ProviderCompletion {
                        tool_calls: vec![ToolCall::local(
                            ToolCallId::new("child-read-again").unwrap(),
                            ToolName::new("read_file").unwrap(),
                            serde_json::json!({"path":self.path}).to_string(),
                        )],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..Default::default()
                    }
                } else {
                    ProviderCompletion {
                        content: Some("CHILD_APPROVAL_FINISHED".into()),
                        finish_reason: Some(FinishReason::Stop),
                        ..Default::default()
                    }
                }
            }
            4 if matches!(self.answer, Answer::Always) => {
                assert_eq!(requests[3].messages.iter().filter(|message| matches!(message, Message::ToolResult { tool_call_id, content, status, .. } if tool_call_id.as_str() == "child-read-again" && content.contains("TERMINAL_APPROVED_CHILD_READ") && *status == ToolStatus::Success)).count(), 1, "Always reuses only the matching approved authority without asking again: {:?}",requests[3].messages);
                ProviderCompletion {
                    content: Some("CHILD_APPROVAL_FINISHED".into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..Default::default()
                }
            }
            4 | 5 => {
                let index = requests.len() - 1;
                assert!(requests[index].messages.iter().any(|message| matches!(message, Message::ToolResult { tool_call_id, content, .. } if tool_call_id.as_str() == "sensitive-child" && content.contains("CHILD_APPROVAL_FINISHED"))), "parent receives child completion once");
                ProviderCompletion {
                    content: Some("TERMINAL_CHILD_APPROVAL_DONE".into()),
                    finish_reason: Some(FinishReason::Stop),
                    ..Default::default()
                }
            }
            count => panic!("duplicate child/provider work: {count}"),
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }
}
async fn journey(answer: Answer) -> anyhow::Result<()> {
    let _admission = terminal_tools_ui::terminal_journey_permit().await;
    let artifact = terminal_artifact();
    let root = support::temp_dir().join(format!(
        "trogonai-terminal-child-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("workspace"))?;
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let workspace = root.join("workspace").canonicalize()?;
    let control = workspace.join(if matches!(answer, Answer::Always) {
        "approval*control?"
    } else {
        "approval-control"
    });
    std::fs::write(&control, "TERMINAL_APPROVED_CHILD_READ")?;
    let backend = native_image_disk::backend(&root, &workspace).await?;
    let scope = StoreScope::isolated(
        trogonai_harness_session::layout::WorkspaceRoot::new(&workspace.to_string_lossy()).unwrap(),
    );
    let keys = Keys::default();
    let screen = Screen::default();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let root_identity = Arc::new(Mutex::new(None));
    let child_identity = Arc::new(Mutex::new(None));
    let wasi = wasmtime_wasi::WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TERM", "xterm-256color")
        .stdin(keys.clone())
        .stdout(screen.clone())
        .stderr(screen.clone())
        .build();
    let capabilities = NativeCapabilityOptions::default()
        .with_tool_roles(support::file_tool_roles(&workspace).await?)
        .with_workspace_info(WorkspaceInfo {
            root: workspace.to_string_lossy().into_owned(),
            cwd: workspace.to_string_lossy().into_owned(),
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: false,
            permission: CommandPermission::Prompt,
        })
        .with_terminal(Arc::new(ScriptedTerminal { keys: keys.clone() }));
    let tool_calls = Arc::new(Mutex::new(Vec::new()));
    let policy = super::terminal_parity_policy::CountingPolicy {
        inner: trogonai_harness_wasmtime_host::NativeHostPolicy::new(capabilities),
        calls: tool_calls.clone(),
        approvals: Arc::default(),
        refuses_approvals: false,
    };
    let state =
        super::terminal_parity_policy::state(policy, HostStores::in_memory().with_sessions(backend.clone()), wasi)
            .with_store_scope(scope.clone())
            .with_provider_service(support::host_provider_service(Arc::new(Provider {
                answer,
                path: control.to_string_lossy().into_owned(),
                requests: requests.clone(),
                backend: backend.clone(),
                scope: scope.clone(),
                root_identity: root_identity.clone(),
            })));
    let application = state.application_client();
    let other_account = trogonai_harness_wasmtime_host::HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(backend.clone()),
    )
    .with_store_scope(StoreScope::isolated(
        trogonai_harness_session::layout::WorkspaceRoot::new(&workspace.to_string_lossy()).unwrap(),
    ))
    .application_client();
    let run = run_terminal_with_state(&artifact, state, None);
    let person = async {
        screen.wait_for(|text| text.contains('┃')).await?;
        keys.press(b"/model rust/test1\r");
        screen.wait_for(|text| text.contains("model: rust/test1")).await?;
        keys.press(b"delegate sensitive child\r");
        screen
            .wait_for(|text| text.contains("1. Allow once") && text.contains("3. Deny"))
            .await?;
        assert_eq!(requests.lock().unwrap().len(), 2, "child provider waits for the human");
        assert!(
            tool_calls.lock().unwrap().is_empty(),
            "no child tool is admitted before the exact approval"
        );
        assert!(
            !screen.text().contains("TERMINAL_APPROVED_CHILD_READ"),
            "unapproved read is not disclosed"
        );
        let pending = application
            .pending_approvals()
            .await
            .map_err(|e| anyhow::anyhow!("pending approvals: {e:?}"))?;
        assert_eq!(pending.len(), 1, "UI corresponds to one canonical operation approval");
        *root_identity.lock().unwrap() = Some(pending[0].approval().root_id.clone());
        *child_identity.lock().unwrap() = Some(pending[0].approval().child_id.clone());
        if matches!(answer, Answer::Always) {
            let trogonai_harness_subagent::communication::ApprovalSubject::Tool { grants, .. } =
                &pending[0].approval().subject
            else {
                panic!("exact child operation offer");
            };
            assert_eq!(
                grants.as_slice(),
                &[trogonai_harness_permissions::SessionGrant::exact(
                    "read",
                    control.to_string_lossy().as_ref()
                )],
                "canonical Always offer names the exact permission and path"
            );
        }
        if let Some(decision) = match answer {
            Answer::Once => Some(trogonai_harness_permissions::PromptAnswer::Once),
            Answer::Always => Some(trogonai_harness_permissions::PromptAnswer::Always),
            Answer::Deny => Some(trogonai_harness_permissions::PromptAnswer::Deny),
            Answer::Cancel | Answer::Quit => None,
        } {
            assert!(
                other_account.answer_approval(&pending[0], decision).await.is_err(),
                "another account cannot use the exact canonical offer"
            );
            application
                .answer_approval(&pending[0], decision)
                .await
                .map_err(|error| anyhow::anyhow!("host-reviewed decision: {error:?}"))?;
            assert!(
                application.answer_approval(&pending[0], decision).await.is_err(),
                "reviewed approval cannot be replayed"
            );
        }
        match answer {
            Answer::Once => keys.press(b"1"),
            Answer::Always => keys.press(b"2"),
            Answer::Deny => keys.press(b"3"),
            Answer::Cancel => keys.press(&[3]),
            Answer::Quit => keys.press(&[4]),
        }
        if matches!(answer, Answer::Quit) {
            return Ok::<(), anyhow::Error>(());
        }
        if matches!(answer, Answer::Cancel) {
            screen.wait_for(|text| text.contains("cancelled")).await?;
            assert!(
                application
                    .pending_approvals()
                    .await
                    .map_err(|error| anyhow::anyhow!("live cancelled approvals: {error:?}"))?
                    .is_empty(),
                "cancel clears canonical waiters while terminal remains alive"
            );
            assert_owners_released(
                backend.as_ref(),
                &scope,
                &pending[0].approval().root_id,
                &pending[0].approval().child_id,
            )
            .await?;
        } else {
            screen
                .wait_for(|text| text.contains("TERMINAL_CHILD_APPROVAL_DONE"))
                .await?;
        }
        keys.press(&[4]);
        Ok(())
    };
    let (ran, person) = tokio::time::timeout(Duration::from_secs(40), async { tokio::join!(run, person) })
        .await
        .map_err(|_| anyhow::anyhow!("child approval timed out: {}", screen.text()))?;
    person.map_err(|error| anyhow::anyhow!("{error}: {}", screen.text()))?;
    ran?;
    if matches!(answer, Answer::Cancel | Answer::Quit) {
        let parent = root_identity.lock().unwrap().clone().expect("canonical root");
        let child = child_identity.lock().unwrap().clone().expect("canonical child");
        assert_owners_released(backend.as_ref(), &scope, &parent, &child).await?;
    }
    assert_eq!(
        requests.lock().unwrap().len(),
        if matches!(answer, Answer::Cancel | Answer::Quit) {
            2
        } else if matches!(answer, Answer::Always) {
            5
        } else {
            4
        }
    );
    let expected_calls = match answer {
        Answer::Once => vec![("read_file".to_owned(), "child-read".to_owned())],
        Answer::Always => vec![
            ("read_file".to_owned(), "child-read".to_owned()),
            ("read_file".to_owned(), "child-read-again".to_owned()),
        ],
        _ => vec![],
    };
    assert_eq!(
        *tool_calls.lock().unwrap(),
        expected_calls,
        "exact admitted call identities and no duplicate effects"
    );
    assert_eq!(std::fs::read_to_string(&control)?, "TERMINAL_APPROVED_CHILD_READ");
    if matches!(answer, Answer::Always) {
        let parent = root_identity.lock().unwrap().clone().expect("canonical root identity");
        let tree = backend
            .authority_open(&scope, parent.as_str().to_owned())
            .await
            .map_err(|error| anyhow::anyhow!("canonical grant scope: {error:?}"))?;
        let bytes = backend
            .authority_read(
                &scope,
                parent.as_str().to_owned(),
                tree,
                parent.as_str().to_owned(),
                false,
            )
            .await
            .map_err(|error| anyhow::anyhow!("canonical grant ledger: {error:?}"))?
            .expect("Always committed root ledger");
        let ledger = trogonai_harness_subagent::communication_store::decode_transport(&bytes, &parent)?;
        let grants = ledger.authority_grants();
        let read = ToolName::new("read_file")?;
        assert_eq!(grants.grants().len(), 1, "one host-reviewed exact grant");
        assert_eq!(
            grants.grants()[0].target_matching,
            trogonai_harness_contracts::permission::SessionGrantTargetMatching::Literal,
            "literal authority survives canonical root ledger reload"
        );
        assert!(grants.allows(&read, control.to_string_lossy().as_ref()));
        assert!(
            !grants.allows(
                &read,
                workspace.join("approval-private-control1").to_string_lossy().as_ref()
            ),
            "Always does not admit a different path"
        );
        assert!(
            !grants.allows(&ToolName::new("write_file")?, control.to_string_lossy().as_ref()),
            "Always does not admit mutation"
        );
    }
    assert!(
        backend
            .application_approvals(scope)
            .await
            .map_err(|e| anyhow::anyhow!("released approvals: {e:?}"))?
            .is_empty(),
        "terminal shutdown releases approval waiters"
    );
    Ok(())
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn host_reviewed_terminal_child_allow_executes_only_its_admitted_operation() -> anyhow::Result<()> {
    journey(Answer::Once).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn host_reviewed_terminal_child_always_executes_only_its_admitted_operation() -> anyhow::Result<()> {
    journey(Answer::Always).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn host_reviewed_terminal_child_deny_does_not_disclose_file_content() -> anyhow::Result<()> {
    journey(Answer::Deny).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_cancel_releases_child_and_approval_waiters() -> anyhow::Result<()> {
    journey(Answer::Cancel).await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-term.wasm")]
#[tokio::test]
async fn terminal_quit_releases_child_and_approval_waiters() -> anyhow::Result<()> {
    journey(Answer::Quit).await
}

async fn assert_owners_released(
    backend: &dyn SessionBackend,
    scope: &StoreScope,
    parent: &trogonai_harness_types::SessionId,
    child: &trogonai_harness_types::SessionId,
) -> anyhow::Result<()> {
    let mut writer = backend
        .writer_open(scope.clone(), parent.as_str().to_owned(), child.as_str().to_owned())
        .await
        .map_err(|error| anyhow::anyhow!("reacquire canonical child writer: {error:?}"))?;
    writer
        .load()
        .await
        .map_err(|error| anyhow::anyhow!("read under reacquired child writer: {error:?}"))?;
    drop(writer);
    let mut transaction = backend
        .transaction_scope(
            scope.clone(),
            parent.as_str().to_owned(),
            child.as_str().to_owned(),
            true,
        )
        .await
        .map_err(|error| anyhow::anyhow!("reacquire child transaction: {error:?}"))?;
    for kind in [
        trogonai_harness_wasmtime_host::core::trogonstack::trogonai::scheduler_transactions::RecordKind::Control,
        trogonai_harness_wasmtime_host::core::trogonstack::trogonai::scheduler_transactions::RecordKind::Ledger,
    ] {
        let lock = transaction
            .acquire_lock(kind)
            .await
            .map_err(|error| anyhow::anyhow!("reacquire canonical child lock: {error:?}"))?;
        drop(lock);
    }
    Ok(())
}
