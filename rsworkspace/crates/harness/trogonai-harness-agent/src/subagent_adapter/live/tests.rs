use std::cell::RefCell;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_subagent::communication::ToolActivityPhase;
use trogonai_harness_subagent::execution::presentation::LivePresentationSink;
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_tooling::{LiveChunk, Stream};
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::lifecycle_id::{ToolLifecycleId, TurnId};
use trogonai_harness_types::recovery::RouteRecoveryStatus;
use trogonai_harness_types::{RouteRecoveryKind, ToolCallId, ToolName};

use crate::context_contract::{
    ContextProvider, InitialContextInput, Interactivity, ProviderContext, StaticContextInput, TransientContextInput,
};
use crate::runtime_deps::{
    CommandOutputSink, DiffBlockSink, NoticeSink, PermissionFeedbackPublisher, RouteRecoverySink, SurfaceContext,
    TextEmission, TextEmitter,
};
use trogonai_harness_types::HttpStatus;

use super::{NO_MCP_RUNTIME, PROVIDER_HTTP_ERROR, checkpoint_refusal, refusal_detail, resolved_view};
use crate::tool_presentation::ToolLifecycleSink;
use crate::worker_event::WorkerEvent;
use trogonai_harness_mcp::access_policy::{ServerIdentity, ToolIdentity, View, authority_generation};
use trogonai_harness_mcp::contract::{ConfigScope, ConfigSource};
use trogonai_harness_mcp::runtime::LiveViewProvider;
use trogonai_harness_permissions::{PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_subagent::authority::{HostAuthority, HostAuthorityInput};
use trogonai_harness_subagent::execution::capture::CommitError;
use trogonai_harness_types::Message;

use super::{ChildLiveView, ChildRecoveryCheckpoints, ChildRun, ChildSurface, LiveRecord};
use crate::runtime_deps::RecoveryCheckpointStore;
use crate::subagent_execution::turn_context::turn_fixture::{RunningTurn, checkpoint};

#[derive(Default)]
struct Watching {
    seen: Mutex<Vec<String>>,
}

impl Watching {
    fn note(&self, entry: String) {
        self.seen.lock().expect("the record is not poisoned").push(entry);
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("the record is not poisoned").clone()
    }
}

impl LivePresentationSink<WorkerEvent> for Watching {
    fn append_text(&self, text: &str) {
        self.note(format!("text: {text}"));
    }

    fn append_tool(&self, tool_name: &ToolName, phase: ToolActivityPhase) {
        self.note(format!("tool: {} {phase:?}", tool_name.as_str()));
    }

    fn append_event(&self, event: &WorkerEvent) {
        self.note(match event {
            WorkerEvent::DiffBlock(payload) => {
                format!("diff: +{} -{}", payload.additions, payload.deletions)
            }
            WorkerEvent::CommandOutputComplete(_) => "command ended".to_owned(),
            WorkerEvent::ToolLifecycle(_) => "lifecycle".to_owned(),
            WorkerEvent::RouteRecoveryStatus(_) => "recovery shown".to_owned(),
            WorkerEvent::ClearRouteRecoveryStatus => "recovery cleared".to_owned(),
            WorkerEvent::AppendUserFeedback(text) => format!("feedback: {text}"),
            WorkerEvent::CommandOutput(chunk) => format!(
                "output: {:?} {} {}",
                chunk.stream,
                chunk.lifecycle_id.is_some(),
                chunk.text
            ),
            other => format!("unexpected: {other:?}"),
        });
    }
}

fn lifecycle() -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(3), ToolCallId::new("q-call").expect("a usable call id"))
}

#[test]
fn the_raw_form_of_what_the_assistant_wrote_is_not_shown_and_the_rendered_form_is() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);

    futures_executor::block_on(async {
        record.push_text(TextEmission::AssistantSource("raw".to_owned())).await;
        record
            .push_text(TextEmission::AssistantRendered("rendered".to_owned()))
            .await;
        record
            .push_text(TextEmission::Operational("said by trogonai".to_owned()))
            .await;
    });

    assert_eq!(
        watching.seen(),
        vec!["text: rendered".to_owned(), "text: said by trogonai".to_owned()]
    );
}

#[test]
fn a_notice_arrives_as_text_so_a_parent_reads_one_stream() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);

    futures_executor::block_on(record.push_system("a server was dropped"));

    assert_eq!(watching.seen(), vec!["text: a server was dropped".to_owned()]);
}

#[test]
fn a_diff_the_caller_still_holds_is_copied_into_the_record() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);
    let payload = DiffEntryPayload {
        preview: Vec::new(),
        additions: 3,
        deletions: 1,
        full: None,
    };

    futures_executor::block_on(record.push_diff_block(&payload));

    assert_eq!(watching.seen(), vec!["diff: +3 -1".to_owned()]);
    assert_eq!(payload.additions, 3);
}

#[test]
fn a_command_that_ended_and_a_tool_that_moved_on_are_both_taken() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);

    futures_executor::block_on(record.complete(lifecycle())).expect("the record takes it");
    record
        .push(ToolLifecycleEvent::Progress {
            id: lifecycle(),
            text: "still going".to_owned(),
        })
        .expect("the record takes it");

    assert_eq!(
        watching.seen(),
        vec!["command ended".to_owned(), "lifecycle".to_owned()]
    );
}

#[test]
fn the_line_a_failed_route_puts_up_is_taken_down_by_the_same_seam() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);

    futures_executor::block_on(async {
        record
            .show(RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast))
            .await;
        record.clear().await;
    });

    assert_eq!(
        watching.seen(),
        vec!["recovery shown".to_owned(), "recovery cleared".to_owned()]
    );
}

#[test]
fn a_line_the_person_wrote_reaches_the_record_as_an_event_rather_than_as_text() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);

    futures_executor::block_on(record.push_user_feedback("do it the other way"));

    assert_eq!(watching.seen(), vec!["feedback: do it the other way".to_owned()]);
}

#[test]
fn a_record_nobody_is_watching_drops_everything_it_is_given() {
    let record = LiveRecord::unwatched();

    futures_executor::block_on(async {
        record
            .push_text(TextEmission::AssistantRendered("rendered".to_owned()))
            .await;
        record.push_system("a notice").await;
        record.clear().await;
        record.complete(lifecycle()).await.expect("nothing to fail");
    });
}

#[derive(Debug, Default)]
struct Briefing {
    project_context: Mutex<Option<String>>,
    interactivity: Mutex<Option<Interactivity>>,
    anything_tracked: Mutex<Option<bool>>,
}

#[async_trait]
impl ContextProvider for Briefing {
    fn id(&self) -> &str {
        "briefing"
    }

    async fn gather_project_context(&self, _input: &InitialContextInput<'_>) -> ProviderContext {
        ProviderContext::default()
    }

    fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>) {
        *self.project_context.lock().expect("the record is not poisoned") = Some(input.project_context.to_owned());
        messages.push(Message::system("what is fixed"));
    }

    async fn append_transient(&self, input: &TransientContextInput<'_>, messages: &mut Vec<Message>) {
        *self.interactivity.lock().expect("the record is not poisoned") = Some(input.interactivity);
        *self.anything_tracked.lock().expect("the record is not poisoned") = Some(input.tracker.is_some());
        messages.push(Message::system("what has moved on"));
    }
}

fn a_run(session: &SessionRuntime) -> ChildRun<'_> {
    ChildRun {
        workspace_root: Path::new("/w"),
        host_workspace: None,
        access_scope: None,
        permission_mode: PermissionMode::Yolo,
        session,
    }
}

#[test]
fn a_child_is_briefed_as_a_run_nobody_is_watching_and_nothing_is_tracking() {
    let provider = Arc::new(Briefing::default());
    let providers: [&dyn ContextProvider; 1] = [provider.as_ref()];
    let session = SessionRuntime::new(8);
    let watching = Watching::default();
    let notices = LiveRecord::shown_to(&watching);
    let surface = ChildSurface::new(&providers, "the project", None, &notices, a_run(&session));
    let mut messages = Vec::new();

    futures_executor::block_on(surface.append_current(&mut messages));

    assert_eq!(
        *provider.interactivity.lock().expect("the record is not poisoned"),
        Some(Interactivity::Noninteractive)
    );
    assert_eq!(
        *provider.anything_tracked.lock().expect("the record is not poisoned"),
        Some(false)
    );
    assert_eq!(messages.len(), 1);
}

#[test]
fn a_child_that_can_reach_no_server_is_briefed_with_the_project_context_alone() {
    let provider = Arc::new(Briefing::default());
    let providers: [&dyn ContextProvider; 1] = [provider.as_ref()];
    let session = SessionRuntime::new(8);
    let watching = Watching::default();
    let notices = LiveRecord::shown_to(&watching);
    let surface = ChildSurface::new(&providers, "the project", None, &notices, a_run(&session));
    let mut messages = Vec::new();

    futures_executor::block_on(surface.append_fixed(&mut messages));

    assert_eq!(
        *provider.project_context.lock().expect("the record is not poisoned"),
        Some("the project".to_owned())
    );
    assert_eq!(messages.len(), 1, "no MCP catalog for a child admitted to no server");
    assert_eq!(messages[0].content(), Some("what is fixed"));
    assert_eq!(watching.seen(), Vec::<String>::new());
}

#[test]
fn a_run_of_output_is_shown_with_the_stream_and_the_call_it_came_from() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);
    let id = lifecycle();

    record.push_output_chunk(Some(&id), Stream::Stderr, "cannot find it\n");

    assert_eq!(watching.seen(), vec!["output: Stderr true cannot find it\n"]);
}

#[test]
fn output_from_a_command_no_tool_call_owns_is_still_shown() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);

    record.push_output_chunk(None, Stream::Stdout, "loose");

    assert_eq!(watching.seen(), vec!["output: Stdout false loose"]);
}

#[test]
fn every_chunk_one_read_produced_is_shown_in_the_order_it_was_produced() {
    let watching = Watching::default();
    let record = LiveRecord::shown_to(&watching);
    let id = lifecycle();
    let chunks = vec![
        LiveChunk {
            stream: Stream::Stdout,
            bytes: b"first\n".to_vec(),
        },
        LiveChunk {
            stream: Stream::Stderr,
            bytes: b"second\n".to_vec(),
        },
    ];

    record.push_output_chunks(Some(&id), &chunks);

    assert_eq!(
        watching.seen(),
        vec!["output: Stdout true first\n", "output: Stderr true second\n"]
    );
}

#[test]
fn a_turn_nobody_is_watching_drops_the_output_it_is_handed() {
    let record = LiveRecord::unwatched();

    record.push_output_chunk(None, Stream::Stdout, "nobody sees this");
    record.push_output_chunks(
        None,
        &[LiveChunk {
            stream: Stream::Stdout,
            bytes: b"nor this".to_vec(),
        }],
    );
}

#[test]
fn a_refusal_carries_the_status_the_gateway_answered_with() {
    let detail = refusal_detail(HttpStatus::new(429), "slow down");
    assert!(detail.contains("429"), "the status is what a person acts on: {detail}");
}

#[test]
fn a_secret_in_a_refusal_body_is_masked_before_it_is_written_down() {
    let detail = refusal_detail(HttpStatus::new(401), "bad key sk-ant-api03-SECRETVALUE00");
    assert!(
        !detail.contains("SECRETVALUE00"),
        "a provider body is attacker-influenced text: {detail}"
    );
}

#[test]
fn the_code_a_refusal_is_filed_under_is_the_one_the_contract_uses() {
    assert_eq!(PROVIDER_HTTP_ERROR, "provider_http_error");
}

fn a_view() -> View {
    View {
        runtime_generation: 4,
        owner_id: "child".to_owned(),
        parent_id: "parent".to_owned(),
        features_visible: true,
        servers: Vec::new(),
        tools: Vec::new(),
    }
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the refusal text is what lets a caller tell this case from a failed walk, and it is the contract under test"
    )
)]
fn a_turn_with_no_mcp_runtime_is_refused_rather_than_shown_an_empty_view() {
    let refused = resolved_view(None, 7).expect_err("there is no view to resolve to");
    assert!(
        refused.to_string().contains(NO_MCP_RUNTIME),
        "a caller has to be able to tell this from a walk that failed: {refused}"
    );
}

#[test]
fn the_two_generations_come_from_different_places() {
    let resolved = resolved_view(Some(a_view()), 7).expect("the view is there");
    assert_eq!(
        resolved.action_authority_generation, 7,
        "the precommit check on a final action reads the whole child's authority"
    );
    assert_ne!(
        resolved.authority_generation, 7,
        "the MCP generation is a hash over what can affect MCP access alone"
    );
}

#[test]
fn a_change_that_cannot_affect_mcp_access_leaves_the_mcp_generation_alone() {
    let one = resolved_view(Some(a_view()), 7).expect("the view is there");
    let two = resolved_view(Some(a_view()), 9).expect("the view is there");
    assert_eq!(
        one.authority_generation, two.authority_generation,
        "otherwise every caller re-reads its catalog whenever anything in the tree moves"
    );
}

#[test]
fn each_way_a_checkpoint_can_be_refused_reads_differently() {
    let reasons = [
        CommitError::InvalidWorkId,
        CommitError::TurnAlreadyCommitted,
        CommitError::SessionCommitFailed,
    ]
    .map(|error| checkpoint_refusal(&error).reason);
    let mut distinct = reasons.to_vec();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        reasons.len(),
        "nobody can retry this, so the only thing the report is good for is saying which refusal happened: {reasons:?}"
    );
}

#[test]
fn a_checkpoint_set_through_the_store_reaches_the_session_under_the_turn() {
    let mut fixture = RunningTurn::new();

    fixture.with_turn(|turn| {
        let cell = RefCell::new(turn);
        let store = ChildRecoveryCheckpoints::new(&cell);
        futures_executor::block_on(store.set(checkpoint())).expect("a checkpoint the session takes");
    });

    assert_eq!(
        fixture.stored_checkpoint(),
        Some(checkpoint()),
        "the seam is only worth having if the write leaves the turn, and the fixture reads the session rather than the turn so that a body of `Ok(())` could not pass this"
    );
}

#[test]
fn the_borrow_the_checkpoint_write_holds_is_released_before_it_returns() {
    let mut fixture = RunningTurn::new();

    fixture.with_turn(|turn| {
            let cell = RefCell::new(turn);
            let store = ChildRecoveryCheckpoints::new(&cell);

            futures_executor::block_on(store.set(checkpoint())).expect("the first checkpoint");
            assert!(
                cell.try_borrow().is_ok(),
                "the mutable borrow spans the await, which is what the `await_holding_refcell_ref` expect on this impl is about; if it outlived the call then every later reader of the turn would panic instead of being refused"
            );
            futures_executor::block_on(store.set(checkpoint())).expect("the second checkpoint");
        });

    assert_eq!(fixture.stored_checkpoint(), Some(checkpoint()));
}

/// The smallest MCP view a host could be holding, owned by the root.
///
/// Every field here is hashed into `authority_generation`, so the values
/// are arbitrary but they have to be non-default: a view of all zeroes and
/// empty strings would hash the same before and after the rebind that
/// `resolve` is supposed to have applied.
fn a_root_view() -> View {
    View {
        runtime_generation: 4,
        owner_id: "root".to_owned(),
        parent_id: "root".to_owned(),
        features_visible: true,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: "docs".to_owned(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 2,
            auth_generation: 3,
        }],
        tools: vec![ToolIdentity {
            name: "search".to_owned(),
            server_name: "docs".to_owned(),
        }],
    }
}

/// A host authority carrying `mcp_view` and as little else as resolves.
fn a_host_holding(mcp_view: Option<View>) -> HostAuthority {
    HostAuthority::capture(HostAuthorityInput {
        tools: vec![ToolName::new("read_file").expect("the test names a tool")],
        integrations: Vec::new(),
        rules: PermissionRuleSet::new(Vec::new()),
        grants: SessionGrants::new(),
        permission_state: SessionPermissions::new(),
        mcp_view,
    })
}

#[test]
fn a_child_whose_host_holds_no_view_is_refused_for_having_no_runtime() {
    let mut fixture = RunningTurn::new().with_live_authority(a_host_holding(None), PermissionMode::Ask);

    let refusal = fixture.with_turn(|turn| {
        let live = ChildLiveView::new(turn);
        futures_executor::block_on(live.resolve()).expect_err("a host holding no view has nothing to resolve against")
    });

    assert_eq!(
        refusal.to_string(),
        NO_MCP_RUNTIME,
        "the walk reached a host and the answer is that this child was never given a runtime, which is a configuration fact rather than something that went wrong"
    );
}

#[test]
fn a_turn_that_reaches_no_host_is_refused_for_the_walk_rather_than_for_the_runtime() {
    let mut fixture = RunningTurn::new();

    let refusal = fixture.with_turn(|turn| {
        let live = ChildLiveView::new(turn);
        futures_executor::block_on(live.resolve()).expect_err("a turn nobody attached to a child resolves nothing")
    });

    assert_ne!(
        refusal.to_string(),
        NO_MCP_RUNTIME,
        "a failed walk and a host holding no view are different answers, and collapsing them would send an operator to configure MCP when the fault is that the turn is not attached to a tree"
    );
}

#[test]
fn the_view_a_child_resolves_is_bound_to_that_child_and_numbered_as_bound() {
    let root_view = a_root_view();
    let as_the_root_held_it = authority_generation(&root_view).get();
    let mut fixture = RunningTurn::new().with_live_authority(a_host_holding(Some(root_view)), PermissionMode::Ask);

    let resolved = fixture.with_turn(|turn| {
        let live = ChildLiveView::new(turn);
        futures_executor::block_on(live.resolve()).expect("a host holding a view")
    });

    assert_eq!(resolved.view.owner_id, "child");
    assert_eq!(resolved.view.parent_id, "parent");
    assert_eq!(
        resolved.authority_generation,
        authority_generation(&resolved.view).get(),
        "the number has to describe the view actually handed back rather than the one the host captured"
    );
    assert_ne!(
        resolved.authority_generation, as_the_root_held_it,
        "ownership is hashed in, so a resolve that skipped the rebind would arrive here carrying the root's number and every later access check would be asking about the wrong holder"
    );
    assert_ne!(
        resolved.authority_generation, resolved.action_authority_generation,
        "both are `u64` and exchanging them compiles; a caller handed them the wrong way round would precommit a final action against a hash that leaves the child's lifecycle out"
    );
}
