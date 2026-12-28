use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_agent::finalization::{PromptOutcome, TurnClosing};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, OfflineTransport};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::runtime::SessionRuntime;
use trogonai_harness_session::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_types::{
    AssistantHistoryTurn, ContentHash, EffortName, ModeId, OperationId, ReasoningEffort, SessionId, TurnOperation,
};

use crate::active_session::{ActiveSessionState, SessionLog, WasmSession};
use crate::fixture::{Collected, active_session, server_state_writing};
use crate::history_turn_committer::{HistoryTurnCommitError, HistoryTurnCommitter, NoCommitter};
use crate::jsonrpc::{ErrorData, ProviderFailure, RequestId};
use crate::mcp_session_seams::McpSessionSeams;
use crate::prompt::handle_prompt::SharedTurn;
use crate::prompt_seam::PromptRequest;
use crate::server::ServerHost;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::{ExecutionAdmission, ExecutionPolicy, ExecutionTerminal};

use super::*;
use crate::prompt::context::CapturedTurnPolicy;
use TurnPresentationOutcome::{Completed, Failed, Interrupted, Paused};

/// A [`McpSessionSeams`] with no real credential backend behind it, for a
/// test session that never actually reaches a server.
///
/// Mirrors [`crate::fixture::mcp_session_seams`], which this test module
/// cannot reach directly.
fn mcp_session_seams() -> McpSessionSeams {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let http = Arc::new(OfflineTransport);
    McpSessionSeams {
        credentials: CredentialStore::new(
            PrivateStore::new(MemoryPrivateDir::new()),
            Arc::new(NoSecretStore),
            Arc::new(clock.clone()),
            Arc::new(timer.clone()),
        ),
        authorizer: Authorizer::new(http, Arc::new(clock), Arc::new(timer), Arc::new(FixedEntropy::zeroed())),
        credential_budget: Duration::from_secs(1),
        limits: Limits::default(),
        app_version: "test".to_owned(),
    }
}

/// A committer that records every turn it is handed and answers `Ok`,
/// so a test can prove the wasm arm actually reaches its seam rather
/// than merely failing to reach `WasmSessionBackend`.
#[derive(Default)]
struct RecordingCommitter {
    calls: RefCell<Vec<HistoryTurn>>,
}

#[async_trait(?Send)]
impl HistoryTurnCommitter for RecordingCommitter {
    async fn commit_history_turn(
        &self,
        _session: &ActiveSessionState,
        _host: &ServerHost,
        turn: &HistoryTurn,
    ) -> Result<(), HistoryTurnCommitError> {
        self.calls.borrow_mut().push(turn.clone());
        Ok(())
    }
}

fn dispatched() -> PromptRequest {
    PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

fn turn() -> (Collected, AcpContext<OfflineTransport>) {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()));
    (sink, context)
}

fn native_session_settings() -> crate::active_session::SessionSettings {
    active_session().settings().clone()
}

fn initial_state() -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("s1").expect("a session id"),
        trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
        UnixMillis::new(100),
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: trogonai_harness_types::ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort")),
            fast_mode: true,
        },
    )
}

fn writable_native_session(host: &ServerHost) -> ActiveSessionState {
    let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let store = PrivateStore::new(dir);
    let root = SessionsRoot::over(store, "/home/ada", OpenMode::Writable);
    let writable = block_on(root.start_conversation_session(initial_state(), &host.log_options, &host.session_host()))
        .expect("a fresh session starts writable");
    ActiveSessionState::detached(
        SessionId::new("s1").expect("a session id"),
        SessionLog::writable(trogonai_harness_session::NativeWritableSession::from_conversation(
            writable,
        )),
        native_session_settings(),
        SessionRuntime::new(8),
        Rc::new(mcp_session_seams()),
        Rc::new(NoCommitter),
    )
}

fn wasm_session(history_turn_committer: Rc<dyn HistoryTurnCommitter>) -> ActiveSessionState {
    ActiveSessionState::wasm(
        SessionId::new("s1").expect("a session id"),
        WasmSession {
            state: initial_state(),
            revision: None,
        },
        native_session_settings(),
        SessionRuntime::new(8),
        history_turn_committer,
    )
}

fn turn_summary(text: &str) -> HistoryTurn {
    HistoryTurn::CompactedSummary(trogonai_harness_types::history::CompactedSummaryHistoryTurn::new(
        text, 1, 0,
    ))
}

#[test]
fn a_length_limited_disposition_stops_the_turn_at_the_token_ceiling_even_on_a_completed_outcome() {
    let (_sink, mut context) = turn();

    context.finalize_turn(
        TurnId::new(1),
        TurnPresentationOutcome::Completed,
        Some(Disposition::LengthLimited),
    );

    assert_eq!(StopReason::MaxOutputTokens, context.stop_reason());
}

#[test]
fn a_tool_call_a_finished_turn_left_open_reads_as_the_turns_outcome() {
    assert_eq!(
        "Tool completion was not reported",
        unfinished_tool_call_text(Completed, false)
    );
    assert_eq!("Cancelled", unfinished_tool_call_text(Interrupted, false));
    assert_eq!("Tool failed", unfinished_tool_call_text(Failed, false));
    assert_eq!(
        "Tool state preserved for recovery",
        unfinished_tool_call_text(Paused, false)
    );
    assert_eq!("Cancelled", unfinished_tool_call_text(Failed, true));
}

#[test]
fn finalizing_a_turn_fails_an_announced_card_that_never_finished() {
    let (sink, mut context) = turn();
    let call = trogonai_harness_types::ToolCall::provider_executed(
        trogonai_harness_types::ToolCallId::new("search_open").expect("not empty"),
        trogonai_harness_types::ToolName::new("exa_search").expect("valid"),
        "{}".to_owned(),
        String::new(),
    );
    context.send_tool_call_pending(&call).expect("sink");

    context.finalize_turn(TurnId::new(1), TurnPresentationOutcome::Paused, None);
    context.finalize_turn(TurnId::new(1), TurnPresentationOutcome::Paused, None);

    let frames = sink.frames();
    assert_eq!(2, frames.len(), "pending then one failed: {frames:?}");
    assert!(frames[1].contains("\"status\":\"failed\""));
    assert!(frames[1].contains("Tool state preserved for recovery"));
}

#[test]
fn a_requested_cancel_finishes_an_open_card_as_cancelled() {
    let (sink, mut context) = turn();
    let call = trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new("call_skipped").expect("not empty"),
        trogonai_harness_types::ToolName::new("read_file").expect("valid"),
        "{}".to_owned(),
    );
    context.send_tool_call_pending(&call).expect("sink");
    context.handles().session.cancel_flag.store(true, Ordering::SeqCst);

    context.finalize_turn(TurnId::new(1), TurnPresentationOutcome::Failed, None);

    let frames = sink.frames();
    assert!(frames[1].contains("Cancelled"), "{frames:?}");
}

#[test]
fn a_failed_outcome_with_no_disposition_is_told_apart_from_a_length_limit_as_refused() {
    let (_sink, mut context) = turn();

    context.finalize_turn(TurnId::new(1), TurnPresentationOutcome::Failed, None);

    assert_eq!(StopReason::Refused, context.stop_reason());
}

#[test]
fn a_turn_the_provider_failed_answers_the_prompt_with_an_error_naming_how() {
    for (stop, failure) in [
        (PromptOutcome::HttpError, ProviderFailure::HttpError),
        (PromptOutcome::ProviderError, ProviderFailure::ProviderError),
        (PromptOutcome::ProviderOutcomeUnknown, ProviderFailure::OutcomeUnknown),
        (PromptOutcome::StreamInterrupted, ProviderFailure::StreamInterrupted),
        (PromptOutcome::RecoveryStalled, ProviderFailure::RecoveryStalled),
    ] {
        let (_sink, mut context) = turn();
        context.finalize_turn(TurnId::new(1), Failed, None);
        context.record_stop(stop);

        let TerminalOutcome::RpcError(error) = context.ending() else {
            panic!(
                "{stop:?} must answer with an error, not a stop reason: {:?}",
                context.ending()
            );
        };
        assert_eq!(error.data, Some(ErrorData::ProviderFailure(failure)), "{stop:?}");
    }
}

#[test]
fn a_turn_the_model_refused_still_ends_as_a_refusal() {
    let (_sink, mut context) = turn();
    context.finalize_turn(TurnId::new(1), Failed, None);
    context.record_stop(PromptOutcome::ContentFilter);

    assert_eq!(
        context.ending(),
        TerminalOutcome::StopReason(StopReason::Refused),
        "only a provider failure becomes an error"
    );
}

#[test]
fn prompt_ending_keeps_the_step_limit_for_a_replayed_operation() {
    let (_sink, mut context) = turn();
    context.handles().lifecycle.name(TurnOperation {
        id: OperationId::new("op-1").expect("an operation id"),
        fingerprint: ContentHash::of(b"prompt"),
        answer: None,
    });
    context.record_stop(PromptOutcome::StepLimit);
    context.note_ending(Failed, None);
    let mut copy = AcpContext::new(
        context.handles().clone(),
        CapturedTurnPolicy::captured_from(&dispatched()),
    );
    copy.take_ending_of(&context);
    let mut operations = Vec::new();
    copy.keep_operations(&mut operations, Some(&copy.ending()));

    assert_eq!(operations.len(), 1);
    let answer = operations[0]
        .answer
        .as_ref()
        .expect("the operation retained its result");
    assert_eq!(answer["stopReason"], "max_turn_requests");
}

#[test]
fn cancellation_takes_precedence_over_a_budget_stop_or_provider_failure() {
    for stop in [
        PromptOutcome::StepLimit,
        PromptOutcome::TokenLimit,
        PromptOutcome::ContentFilter,
        PromptOutcome::ProviderError,
    ] {
        let (_sink, mut context) = turn();
        context.record_stop(stop);
        context.handles().session.cancel_flag.store(true, Ordering::SeqCst);
        context.finalize_turn(TurnId::new(1), Failed, None);
        assert_eq!(context.ending(), TerminalOutcome::StopReason(StopReason::Cancelled));
    }
}

#[test]
fn a_plain_completion_leaves_the_stop_reason_the_turn_already_started_with() {
    let (_sink, mut context) = turn();

    context.finalize_turn(TurnId::new(1), TurnPresentationOutcome::Completed, None);

    assert_eq!(StopReason::EndTurn, context.stop_reason());
}

#[test]
fn a_session_with_nowhere_to_write_refuses_to_propagate_a_history_turn() {
    let host = crate::fixture::server_host();
    let session = active_session();

    let result = block_on(persist_acp_history_turn(
        &session,
        turn_summary("nothing to write to"),
        &host,
        None,
    ));

    assert!(matches!(result, Err(HistoryTurnError::Unavailable)));
}

#[test]
fn a_wasm_session_commits_a_history_turn_through_its_committer() {
    let host = crate::fixture::server_host();
    let committer = Rc::new(RecordingCommitter::default());
    let session = wasm_session(committer.clone() as Rc<dyn HistoryTurnCommitter>);

    block_on(persist_acp_history_turn(
        &session,
        turn_summary("a turn the wasm arm commits through its seam"),
        &host,
        None,
    ))
    .expect("the committer accepts the turn");

    assert_eq!(committer.calls.borrow().len(), 1);
}

#[test]
fn a_wasm_session_with_no_committer_wired_names_its_gap_instead_of_pretending_the_turn_was_kept() {
    let host = crate::fixture::server_host();
    let session = wasm_session(Rc::new(NoCommitter));

    let result = block_on(persist_acp_history_turn(
        &session,
        turn_summary("wasm has nowhere durable to go yet"),
        &host,
        None,
    ));

    assert!(matches!(
        result,
        Err(HistoryTurnError::HistoryTurnCommit(HistoryTurnCommitError::Unsupported))
    ));
}

#[test]
fn a_native_session_with_a_writable_log_commits_the_turn_to_it() {
    let host = crate::fixture::server_host();
    let session = writable_native_session(&host);

    block_on(persist_acp_history_turn(
        &session,
        turn_summary("a turn worth keeping"),
        &host,
        None,
    ))
    .expect("a writable session accepts the turn");

    assert!(
        session.runtime.borrow().history().iter().any(|turn| matches!(
            turn,
            HistoryTurn::CompactedSummary(summary) if summary.summary == "a turn worth keeping"
        )),
        "the turn is in the runtime's own history regardless of the durable write"
    );
}

#[test]
fn a_retry_of_a_prompt_the_provider_failed_replays_the_typed_error() {
    let committer = Rc::new(RecordingCommitter::default());
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(wasm_session(committer.clone() as Rc<dyn HistoryTurnCommitter>));
    let handles = state.prompt_handles().expect("a session to run in");
    let mut context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()));
    context.handles().lifecycle.name(TurnOperation {
        id: OperationId::new("op-1").expect("an operation id"),
        fingerprint: ContentHash::of(b"prompt"),
        answer: None,
    });
    context.finalize_turn(TurnId::new(1), Failed, None);
    context.record_stop(PromptOutcome::HttpError);
    let shared = SharedTurn::new(Rc::new(RefCell::new(context)));

    let mut user = UserTurn::new("hi");
    user.operations.push(TurnOperation {
        id: OperationId::new("earlier").expect("an earlier operation id"),
        fingerprint: ContentHash::of(b"earlier prompt"),
        answer: None,
    });
    block_on(shared.propagate_history_turn(AssistantHistoryTurn::new(user, "").into()))
        .expect("the committer accepts the turn");

    let calls = committer.calls.borrow();
    let operations = &calls[0].user().expect("a turn with a user").operations;
    assert_eq!(operations.len(), 2);
    let policy = crate::execution_policy::MemoryExecutionPolicy::remembering(operations.clone());
    let expected = crate::jsonrpc::RpcError::provider_failure(ProviderFailure::HttpError);
    for operation in operations {
        assert_eq!(
            block_on(policy.admit(&operation.id, operation.fingerprint)),
            Ok(ExecutionAdmission::Terminal(ExecutionTerminal::Error {
                code: expected.code,
                message: expected.message.clone(),
                data: expected.data.as_ref().map(ErrorData::to_value),
            }))
        );
    }
}
