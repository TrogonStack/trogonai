use super::*;
use crate::embedding::PromptImage;
use trogonai_harness_contracts::HostToolReplayPolicy::{Idempotent, Never};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerId};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore};
use trogonai_harness_mcp::server_runtime::catalog_snapshot::CatalogSnapshot;

#[test]
fn prompt_blocks_keep_the_wire_key_order() {
    let images = [PromptImage {
        bytes: vec![1, 2, 3],
        media_type: "image/png".to_owned(),
    }];
    let encoded = serde_json::to_string(&prompt_blocks("hello", &images)).expect("blocks serialize");

    assert_eq!(
        r#"[{"type":"text","text":"hello"},{"type":"image","data":"AQID","mimeType":"image/png"}]"#,
        encoded
    );
}

/// A tool that answers the questions [`repeats_safely`] asks.
struct Declared {
    spec: trogonai_harness_contracts::ToolSpec,
    replay: Option<trogonai_harness_contracts::HostToolReplayPolicy>,
    command_reads_only: Option<bool>,
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_contracts::Tool for Declared {
    fn spec(&self) -> &trogonai_harness_contracts::ToolSpec {
        &self.spec
    }
    fn host_execution_policy(&self) -> Option<trogonai_harness_contracts::HostToolExecutionPolicy> {
        let replay = self.replay?;
        trogonai_harness_contracts::HostToolExecutionPolicy::new(
            trogonai_harness_contracts::HostToolEffect::Write,
            trogonai_harness_contracts::HostToolConcurrency::Serial,
            replay,
        )
        .ok()
    }
    fn uses_command_authority(&self, _: &Value) -> bool {
        self.command_reads_only.is_some()
    }
    fn call_reads_only(&self, _: &Value) -> bool {
        self.command_reads_only == Some(true)
    }
    async fn call(
        &self,
        _: Value,
        _: &trogonai_harness_contracts::ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        unreachable!("only asked whether a call repeats safely")
    }
}

#[test]
fn a_rerun_repeats_only_a_call_known_to_be_safe_to_run_twice() {
    let call = ToolCall::local(
        ToolCallId::new("call-1").unwrap(),
        trogonai_harness_types::ToolName::new("tool").unwrap(),
        "{}".to_owned(),
    );
    for (replay, command_reads_only, repeats) in [
        (None, None, true),
        (None, Some(true), true),
        (None, Some(false), false),
        (Some(Idempotent), None, true),
        (Some(Never), None, false),
    ] {
        let tool = Declared {
            spec: trogonai_harness_contracts::ToolSpec {
                name: trogonai_harness_types::ToolName::new("tool").unwrap(),
                description: String::new(),
                input_schema: serde_json::json!({"type": "object"}),
                risk: trogonai_harness_contracts::ToolRisk::Reversible,
                permission_target: trogonai_harness_contracts::PermissionTarget::default(),
                permission_category: None,
            },
            replay,
            command_reads_only,
        };
        assert_eq!(
            repeats_safely(&tool, &call),
            repeats,
            "replay {replay:?}, command reads only {command_reads_only:?}"
        );
    }
}

#[test]
fn a_rerun_of_a_call_no_registered_tool_answers_repeats_only_a_published_mcp_tool_that_says_so() {
    let mut server = crate::fixture::mcp_server_with_tools("docs", &["search", "save"]);
    server.connection.tool_catalog.tools[0].annotations_json = Some(r#"{"readOnlyHint":true}"#.to_owned());
    let catalog = CatalogSnapshot::of_servers(&[server], 1, false);
    let published = |name: &str| {
        catalog
            .published_tool(name)
            .is_some_and(|(_, tool)| tool.repeats_safely())
    };
    let tools = trogonai_harness_tooling::Registry::new();
    let call = |name: &str| {
        ToolCall::local(
            ToolCallId::new("call-1").unwrap(),
            trogonai_harness_types::ToolName::new(name).unwrap(),
            "{}".to_owned(),
        )
    };

    assert!(call_repeats_safely(&tools, published, &call("mcp__docs__search")));
    assert!(!call_repeats_safely(&tools, published, &call("mcp__docs__save")));
    assert!(!call_repeats_safely(&tools, published, &call("gone")));
}

/// Never asked to wait: this test runs no guarded effect.
struct NoTimer;

#[async_trait::async_trait]
impl trogonai_harness_host::Timer for NoTimer {
    async fn sleep(&self, _: std::time::Duration) {
        std::future::pending().await
    }
}

#[test]
fn a_prompt_after_another_writer_moved_the_journal_is_told_so_not_that_an_event_is_invalid() {
    futures_executor::block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let id = JournalId::new("moved-session").expect("journal identity");
        let claim = store
            .claim(ClaimRequest {
                journal_id: id.clone(),
                worker: WorkerId::new("worker").expect("worker identity"),
                predecessor: None,
                deadline: trogonai_harness_types::UnixMillis::new(1_000),
                recovery_limit: RecoveryLimit::new(2).expect("bounded recovery"),
            })
            .await
            .expect("worker claim");
        let authority = crate::worker_handoff::WorkerAuthority::new(store, claim).expect("current claim");
        let session = SessionJournal::default();
        session
            .open(Arc::new(authority.clone()), id.clone())
            .await
            .expect("open journal");
        session.bind_worker(
            authority.clone(),
            trogonai_harness_host::claim_guard::ClaimWait {
                clock: Arc::new(FixedClock::new()),
                timer: Arc::new(NoTimer),
                cancel: trogonai_harness_host::CancelToken::new(),
            },
        );
        // A waiting follow-up may arrive behind the session; a withdrawn one may not.
        let other = JournalInputId::new("other-prompt").expect("input identity");
        let mut writer = Journal::open(Arc::new(authority), id)
            .await
            .expect("open the other writer");
        for event in [
            JournalEvent::InputAccepted(JournalInput {
                id: other.clone(),
                operation: None,
                kind: InputKind::FollowUp,
                text: "hello".to_owned(),
            }),
            JournalEvent::InputWithdrawn(other),
        ] {
            writer.append(event).await.expect("the other writer moves the journal");
        }

        assert_eq!(
            session.begin("prompt", &serde_json::json!({"prompt": []})).await,
            Err(JournalError::Order)
        );
    });
}
