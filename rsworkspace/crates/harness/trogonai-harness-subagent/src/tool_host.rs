//! What stands between the subagent tool and the manager underneath it.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the managed host, its options and its status publisher share option and status types that each refer back to the others, so the coupling runs both ways by design"
    )
)]

use serde_json::{Map, Value};
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_permissions::{RootContextError, RootUserContext};
use trogonai_harness_session::child_store::ChildStoreError;
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_types::operation::BoundOperationId;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, WorkId};
use trogonai_harness_workspace::worktree::IsolationUnavailableError;

use crate::approval_persistence::DurableError;
use crate::child_limit::ChildLimit;
use crate::child_worktree::{ISOLATION_UNAVAILABLE, WorktreeReport, isolation_refusal_reason};
use crate::command::{Command, CreateCommand, MessageCommand, RelationshipAction, RelationshipCommand};
use crate::control_store::{render_configuration, render_event, render_message};
use crate::create_store::{self, IdentityResolution, RecordError};
use crate::fingerprint::RequestFingerprint;
use crate::lifecycle::State;
use crate::manager::inspection::{InspectedHistoryTurn, InspectedToolActivity, Inspection, InspectionSourceError};
use crate::manager::{Execution, Failure, FailureCode};
use crate::name::OperationId;
use crate::operation::OperationIdentitySource;
use crate::outcome::{ErrorCode, Outcome, OutcomeReport, OutcomeStatus};
use crate::tool_host::options::Defaults;

pub mod authority;
pub mod managed;
pub mod options;
pub mod recovery;
pub mod status_publisher;

pub use status_publisher::{ProgressSink, StatusPublisher, attach_status_presentation};

/// The child one command is about, when it is about one.
///
/// A create names no child, because the child it is about does not exist until
/// the create has run, and a milestone names none because it is about the
/// caller itself.
#[must_use]
pub const fn command_target(command: &Command) -> Option<&SessionId> {
    match command {
        Command::Create(_) | Command::Message(MessageCommand::Milestone { .. }) => None,
        Command::Message(MessageCommand::Send { id, .. }) => Some(id),
        Command::Inspect(inspect) => Some(&inspect.id),
        Command::Relationship(relationship) => Some(&relationship.id),
        Command::Configure(configure) => Some(&configure.id),
        Command::Lifecycle(lifecycle) => Some(&lifecycle.id),
    }
}

/// Whether a relationship change that could not read its approval may retry.
///
/// Only the three refusals that describe a race are worth another attempt. The
/// rest are decisions about the request itself, and a second read would reach
/// the same one.
#[must_use]
pub const fn relationship_continuation_load_retryable(error: DurableError) -> bool {
    matches!(
        error,
        DurableError::LockBusy | DurableError::StoreUnavailable | DurableError::CommitIndeterminate
    )
}

/// What an operation's outcome does to the identity it was reserved under.
///
/// A receipt retires the reservation because the operation produced a child. An
/// inspection retires it too: it changed nothing, so nothing is left to replay.
/// A refusal retires it only when asking again would land on the same answer.
#[must_use]
pub const fn operation_identity_resolution(result: &Result<Execution, Failure>) -> IdentityResolution {
    match result {
        Ok(Execution::Receipt(_)) => IdentityResolution::Receipt,
        Ok(Execution::Inspection(_)) => IdentityResolution::StableFailure,
        Err(failure) => {
            if matches!(failure.code, FailureCode::ControlCommitIndeterminate) {
                IdentityResolution::CommitIndeterminate
            } else if failure.retryable {
                IdentityResolution::RetryableFailure
            } else {
                IdentityResolution::StableFailure
            }
        }
    }
}

/// Rewrites what an operation running under a retired identity is told.
///
/// A caller whose identity was not admitted is replaying something the record
/// has already let go of, and the reason its command failed on the merits is
/// not the reason it should hear: the identity expired. The two refusals that
/// already say exactly that are left alone, and so is anything retryable, since
/// a retry under a retired identity still has to be told to stop rather than to
/// try again.
pub fn normalize_retired_result(
    identity_admitted: bool,
    result: Result<Execution, Failure>,
) -> Result<Execution, Failure> {
    let Err(failure) = &result else {
        return result;
    };
    if identity_admitted
        || failure.retryable
        || matches!(
            failure.code,
            FailureCode::OperationConflict | FailureCode::OperationReplayExpired
        )
    {
        return result;
    }
    Err(Failure::execute(FailureCode::OperationReplayExpired))
}

/// What a person is asked to approve when a relationship change needs approval.
///
/// A detach has no label because a detach is never put to anybody: taking a
/// parent away needs no permission from the parent it is taken from. The
/// reference reaches that arm as `unreachable`; this returns nothing instead,
/// so a caller that does reach it has an answer rather than a crash.
#[must_use]
pub const fn relationship_approval_label(action: RelationshipAction) -> Option<&'static str> {
    match action {
        RelationshipAction::Attach => Some("Attach existing subagent"),
        RelationshipAction::Reparent => Some("Reparent subagent"),
        RelationshipAction::Detach => None,
    }
}

/// What a relationship change waiting on somebody asked for, as its answer repeats it.
#[derive(serde::Serialize)]
struct RelationshipApprovalRequest<'a> {
    action: &'a str,
    approval_id: &'a str,
}

/// The answer that tells a model its relationship change is waiting on somebody.
///
/// It carries the approval's own identity, so the model can ask about it again
/// without having to remember what it asked for.
#[must_use]
pub fn encode_relationship_approval_intent(
    operation_id: &OperationId,
    relationship: &RelationshipCommand,
    max_result_bytes: usize,
) -> String {
    #[expect(clippy::expect_used, reason = "a struct of two strings always serializes")]
    let requested = serde_json::to_string(&RelationshipApprovalRequest {
        action: relationship.action.label(),
        approval_id: operation_id.as_str(),
    })
    .expect("two strings always serialize");
    let encoded = Outcome {
        operation_id: operation_id.clone(),
        child_id: Some(relationship.id.clone()),
        cursor: None,
        report: OutcomeReport::Reached {
            status: OutcomeStatus::AwaitingApproval,
            requested,
            verbatim: false,
        },
    }
    .render();
    if encoded.len() <= max_result_bytes {
        return encoded;
    }
    bounded_failure(
        operation_id,
        Some(&relationship.id),
        "result_too_large",
        false,
        max_result_bytes,
    )
}

/// A refusal small enough to hand back, whatever it had to say.
///
/// A refusal that will not fit is replaced by one that says only that, with the
/// child it was about dropped, because the child's name is the only part of a
/// refusal whose length the host does not choose.
#[must_use]
pub fn bounded_failure(
    operation_id: &OperationId,
    child_id: Option<&SessionId>,
    code: &str,
    retryable: bool,
    max_result_bytes: usize,
) -> String {
    let refusal = |child: Option<&SessionId>, code: &str| {
        Outcome {
            operation_id: operation_id.clone(),
            child_id: child.cloned(),
            cursor: None,
            report: OutcomeReport::Refused {
                code: ErrorCode::new(code),
                retryable,
                reason: None,
                verbatim: None,
            },
        }
        .render()
    };
    let encoded = refusal(child_id, code);
    if encoded.len() <= max_result_bytes {
        return encoded;
    }
    refusal(None, "result_too_large")
}

/// A refusal for a root at one of its [`ChildLimit`]s, carrying what the model should do instead.
///
/// The guidance rides in the refusal's reason, which a host reading the envelope back hands on
/// to the model; a refusal too long to carry it falls back to [`bounded_failure`].
#[must_use]
pub fn limit_refusal(
    operation_id: &OperationId,
    child_id: Option<&SessionId>,
    limit: ChildLimit,
    max_result_bytes: usize,
) -> String {
    let encoded = Outcome {
        operation_id: operation_id.clone(),
        ..Outcome::limit_refused(operation_id.as_str(), limit)
    }
    .about(child_id.cloned(), None)
    .render();
    if encoded.len() <= max_result_bytes {
        return encoded;
    }
    bounded_failure(operation_id, child_id, limit.code(), false, max_result_bytes)
}

/// A refusal for a child that asked for a worktree it cannot have.
///
/// The reason names what went wrong and what to do instead, because the code
/// alone is the same for every cause. Never retryable as it stands: each cause
/// is lifted only by the model dropping isolation or the user fixing what the
/// reason names.
#[must_use]
pub fn isolation_refusal(
    operation_id: &OperationId,
    why: &IsolationUnavailableError,
    max_result_bytes: usize,
) -> String {
    let encoded = Outcome {
        operation_id: operation_id.clone(),
        ..Outcome::refused(operation_id.as_str(), ISOLATION_UNAVAILABLE, false)
    }
    .with_reason(Some(isolation_refusal_reason(why)))
    .render();
    if encoded.len() <= max_result_bytes {
        return encoded;
    }
    bounded_failure(operation_id, None, ISOLATION_UNAVAILABLE, false, max_result_bytes)
}

/// The document a model-facing dispatch answers a command with.
#[must_use]
pub fn encode_result(
    operation_id: &OperationId,
    result: &Result<Execution, Failure>,
    max_result_bytes: usize,
    wait_timed_out: bool,
) -> String {
    encode_result_with_worktree(operation_id, result, max_result_bytes, wait_timed_out, None)
}

/// What a receipt's `requested` document reports about the operation it settled.
#[derive(serde::Serialize)]
struct ReceiptRequest {
    outcome: &'static str,
    generation: u64,
    event_sequence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<Value>,
}

/// What a reached receipt asked for, as the JSON a model is shown.
#[expect(
    clippy::expect_used,
    reason = "a struct of strings, integers and a JSON value always serializes"
)]
fn receipt_request_json(receipt: &crate::operation::OperationReceipt, worktree: Option<&WorktreeReport>) -> String {
    serde_json::to_string(&ReceiptRequest {
        outcome: receipt.code.label(),
        generation: receipt.generation,
        event_sequence: receipt.event_sequence,
        next: receipt.code.guidance(),
        worktree: worktree.map(WorktreeReport::render),
    })
    .expect("strings, integers and a JSON value always serialize")
}

/// [`encode_result`], with what became of an isolated child's worktree in a
/// receipt's `requested` document.
///
/// Without a report the document is exactly what [`encode_result`] has always
/// written.
#[must_use]
pub fn encode_result_with_worktree(
    operation_id: &OperationId,
    result: &Result<Execution, Failure>,
    max_result_bytes: usize,
    wait_timed_out: bool,
    worktree: Option<&WorktreeReport>,
) -> String {
    let (child_id, cursor, report) = match result {
        Ok(Execution::Receipt(receipt)) => (
            Some(receipt.target_id.clone()),
            None,
            OutcomeReport::Reached {
                status: OutcomeStatus::Reached(receipt.code),
                requested: receipt_request_json(receipt, worktree),
                verbatim: false,
            },
        ),
        Ok(Execution::Inspection(inspection)) => (
            Some(inspection.child_id.clone()),
            inspection.next_cursor,
            OutcomeReport::Reached {
                status: if wait_timed_out {
                    OutcomeStatus::WaitTimedOut
                } else {
                    inspection
                        .status
                        .map_or(OutcomeStatus::Inspected, OutcomeStatus::Settled)
                },
                requested: render_inspection(inspection).to_string(),
                verbatim: false,
            },
        ),
        Err(failure) => (
            None,
            None,
            OutcomeReport::Refused {
                code: ErrorCode::new(failure.code.label()),
                retryable: failure.retryable,
                reason: None,
                verbatim: None,
            },
        ),
    };
    let encoded = Outcome {
        operation_id: operation_id.clone(),
        child_id: child_id.clone(),
        cursor,
        report,
    }
    .render();
    if encoded.len() <= max_result_bytes {
        return encoded;
    }
    Outcome {
        operation_id: operation_id.clone(),
        child_id,
        cursor,
        report: OutcomeReport::Refused {
            code: ErrorCode::new("result_too_large"),
            retryable: true,
            reason: None,
            verbatim: None,
        },
    }
    .render()
}

/// The JSON [`std.json.Stringify.value`] would write for one [`Inspection`],
/// as `encode_result`'s `requested` field.
fn render_inspection(inspection: &Inspection) -> Value {
    let mut object = Map::new();
    object.insert("child_id".to_owned(), inspection.child_id.as_str().into());
    object.insert("generation".to_owned(), inspection.generation.into());
    object.insert("restart_required".to_owned(), inspection.restart_required.into());
    object.insert("status".to_owned(), optional_text(inspection.status.map(State::label)));
    object.insert(
        "configuration".to_owned(),
        inspection.configuration.as_ref().map_or(Value::Null, |configuration| {
            Value::Object(render_configuration(configuration))
        }),
    );
    object.insert(
        "relationship_selected".to_owned(),
        inspection.relationship_selected.into(),
    );
    object.insert(
        "parent_id".to_owned(),
        optional_text(inspection.parent_id.as_ref().map(SessionId::as_str)),
    );
    object.insert(
        "messages".to_owned(),
        Value::Array(inspection.messages.iter().map(render_message).collect()),
    );
    object.insert(
        "history".to_owned(),
        Value::Array(inspection.history.iter().map(render_history_turn).collect()),
    );
    object.insert(
        "history_len".to_owned(),
        optional_number(inspection.history_len.map(|len| len as u64)),
    );
    object.insert("history_truncated".to_owned(), inspection.history_truncated.into());
    object.insert(
        "history_error".to_owned(),
        optional_text(inspection.history_error.map(InspectionSourceError::label)),
    );
    object.insert(
        "events".to_owned(),
        Value::Array(inspection.events.iter().map(render_event).collect()),
    );
    object.insert(
        "tool_activity_selected".to_owned(),
        inspection.tool_activity_selected.into(),
    );
    object.insert(
        "tool_activity".to_owned(),
        Value::Array(inspection.tool_activity.iter().map(render_tool_activity).collect()),
    );
    object.insert(
        "tool_activity_truncated".to_owned(),
        inspection.tool_activity_truncated.into(),
    );
    object.insert(
        "tool_activity_error".to_owned(),
        optional_text(inspection.tool_activity_error.map(InspectionSourceError::label)),
    );
    object.insert(
        "failure_work_id".to_owned(),
        optional_text(inspection.failure.as_ref().map(|failure| failure.work_item_id.as_str())),
    );
    object.insert(
        "failure_reason".to_owned(),
        optional_text(inspection.failure.as_ref().map(|failure| failure.reason.as_str())),
    );
    object.insert(
        "next_cursor".to_owned(),
        inspection
            .next_cursor
            .as_ref()
            .map_or(Value::Null, |cursor| cursor.to_string().into()),
    );
    // Only an isolated child has one, so every other inspection reads as it
    // always has.
    if let Some(worktree) = &inspection.worktree {
        object.insert("worktree".to_owned(), worktree.render_summary());
    }
    Value::Object(object)
}

/// The same [`InspectedText`](crate::manager::inspection::InspectedText) sits under both `user`
/// and `assistant` here, each split into its own text field and its own `_truncated` flag,
/// which is the shape a derive on [`Inspection`] cannot produce: one embedded struct cannot
/// carry two different field-name pairs depending on where it is embedded.
fn render_history_turn(turn: &InspectedHistoryTurn) -> Value {
    let mut object = Map::new();
    object.insert("kind".to_owned(), turn.kind.label().into());
    object.insert(
        "work_id".to_owned(),
        optional_text(turn.work_id.as_ref().map(WorkId::as_str)),
    );
    object.insert(
        "user".to_owned(),
        optional_text(turn.user.as_ref().map(|text| text.text.as_str())),
    );
    object.insert(
        "assistant".to_owned(),
        optional_text(turn.assistant.as_ref().map(|text| text.text.as_str())),
    );
    object.insert(
        "user_truncated".to_owned(),
        turn.user.as_ref().is_some_and(|text| text.truncated).into(),
    );
    object.insert(
        "assistant_truncated".to_owned(),
        turn.assistant.as_ref().is_some_and(|text| text.truncated).into(),
    );
    Value::Object(object)
}

fn render_tool_activity(activity: &InspectedToolActivity) -> Value {
    let mut object = Map::new();
    object.insert("sequence".to_owned(), activity.sequence.into());
    object.insert("revision".to_owned(), activity.revision.into());
    object.insert("timestamp_ms".to_owned(), activity.timestamp_ms.as_millis().into());
    object.insert(
        "work_id".to_owned(),
        optional_text(activity.work_id.as_ref().map(OperationId::as_str)),
    );
    object.insert("tool_name".to_owned(), activity.tool_name.as_str().into());
    object.insert("phase".to_owned(), activity.phase.label().into());
    Value::Object(object)
}

fn optional_text(text: Option<&str>) -> Value {
    text.map_or(Value::Null, Value::from)
}

fn optional_number(number: Option<u64>) -> Value {
    number.map_or(Value::Null, Value::from)
}

/// Fills in what a create did not ask for from what the host runs as.
///
/// Only the two the child can be started without. Everything else a create
/// carries was settled when the command was validated.
pub fn apply_create_defaults(create: &mut CreateCommand, defaults: &Defaults) {
    if create.configuration.model.is_none() {
        create.configuration.model = Some(defaults.model.clone());
    }
    if create.configuration.effort.is_none() {
        create.configuration.effort = Some(defaults.effort.clone());
    }
}

/// The session a child starts life as.
#[must_use]
pub fn fresh_child_state(
    child_id: SessionId,
    workspace_root: WorkspaceRoot,
    create: &CreateCommand,
    defaults: &Defaults,
    now: UnixMillis,
) -> DurableSessionState {
    let preferences = DurableSessionPreferences {
        provider: None,
        service_tier: defaults.service_tier,
        model: create
            .configuration
            .model
            .clone()
            .unwrap_or_else(|| defaults.model.clone()),
        effort: create
            .configuration
            .effort
            .clone()
            .unwrap_or_else(|| defaults.effort.clone()),
        fast_mode: defaults.fast_mode,
    };
    let mut state = DurableSessionState::new(child_id, workspace_root, now, preferences);
    state.conversation_language = defaults.conversation_language.clone();
    state
}

/// What a person asked for, when a command is one a person queued.
///
/// A milestone is the child reporting on itself and an inspection asks nothing,
/// so neither is a request anybody made of the model.
#[must_use]
pub fn human_queued_root_user_message(command: &Command) -> Option<&str> {
    match command {
        Command::Create(create) => create.prompt.as_deref(),
        Command::Message(MessageCommand::Send { content, .. }) => Some(content.as_str()),
        Command::Message(MessageCommand::Milestone { .. })
        | Command::Inspect(_)
        | Command::Relationship(_)
        | Command::Configure(_)
        | Command::Lifecycle(_) => None,
    }
}

/// The root-user context a person's queued command runs under.
///
/// There is no history behind it: a command a person typed at the host is the
/// first thing anybody asked, so the context is that one request and nothing
/// else.
///
/// # Errors
///
/// [`RootContextError`] when the request will not fit the context's budget.
pub fn build_human_queued_root_user_context(command: &Command) -> Result<Option<RootUserContext>, RootContextError> {
    human_queued_root_user_message(command)
        .map(|request| RootUserContext::from_history(request, &[]))
        .transpose()
}

/// Whether the record already holds the create this reservation was for.
///
/// Asked after a write whose landing is unknown. The reservation counts as
/// committed only when the entry filed under it asks for the same thing and
/// names the same child, because a matching identity alone would also match a
/// create that asked for something else.
///
/// # Errors
///
/// [`create_store::LoadError`] when the record will not read back.
pub async fn reservation_was_committed(
    store: &mut (impl create_store::persistence::ReservationTransaction + ?Sized),
    operation_id: &OperationId,
    request_fingerprint: &RequestFingerprint,
    child_id: &SessionId,
) -> Result<bool, create_store::LoadError> {
    let Some(observed) = store.load_optional().await? else {
        return Ok(false);
    };
    let Some(entry) = observed.find(operation_id) else {
        return Ok(false);
    };
    Ok(&entry.request_fingerprint == request_fingerprint && &entry.child_id == child_id)
}

/// Whether the record already holds this reservation.
///
/// # Errors
///
/// [`create_store::LoadError`] when the record will not read back.
pub async fn outstanding_identity_was_committed(
    store: &mut (impl create_store::persistence::ReservationTransaction + ?Sized),
    operation_id: &OperationId,
) -> Result<bool, create_store::LoadError> {
    let Some(observed) = store.load_optional().await? else {
        return Ok(false);
    };
    Ok(observed.has_outstanding(operation_id))
}

/// Whether the record has already let this reservation go.
///
/// A root with no record at all has let go of everything, which is why nothing
/// filed reads as settled here and as uncommitted in
/// [`outstanding_identity_was_committed`].
///
/// # Errors
///
/// [`create_store::LoadError`] when the record will not read back.
pub async fn outstanding_identity_completion_was_committed(
    store: &mut (impl create_store::persistence::ReservationTransaction + ?Sized),
    operation_id: &OperationId,
) -> Result<bool, create_store::LoadError> {
    let Some(observed) = store.load_optional().await? else {
        return Ok(true);
    };
    Ok(!observed.has_outstanding(operation_id))
}

/// Why a root could not be given the issuance its next operation runs under.
#[derive(Debug, thiserror::Error)]
pub enum IdentityIssueError {
    /// The writer's lock on the record was not taken.
    #[error(transparent)]
    Lock(#[from] create_store::LockError),
    /// The record would not read back.
    #[error(transparent)]
    Load(#[from] create_store::LoadError),
    /// The record would not be filed.
    #[error(transparent)]
    Save(#[from] create_store::SaveError),
    /// The record will not hold another reservation.
    #[error(transparent)]
    Record(#[from] RecordError),
}

/// Takes the issuance one root's next manager operation will run under.
///
/// Asking twice for the same invocation hands back the same issuance, which is
/// what makes a retry a retry rather than a second create. A write whose
/// landing is unknown is read back before it is reported, because a reservation
/// that did land and is reported as failed would be handed out again to
/// somebody else.
///
/// Here the caller hands one in, because the hold is not exclusive and every other helper in
/// this module already takes the store rather than the thing that opens it.
///
/// # Errors
///
/// [`IdentityIssueError`] naming which step refused.
pub async fn issue_manager_operation_identity(
    store: &mut create_store::Store<'_>,
    root_id: &SessionId,
    invocation_id: &str,
    source: OperationIdentitySource,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<u64, IdentityIssueError> {
    let _lock = store.acquire_lock(clock, timer, cancel).await?;
    issue_locked_manager_operation_identity(store, root_id, invocation_id, source).await
}

/// Issue an identity through an already locked host reservation capability.
///
/// # Errors
/// Preserves record, load and save failures, reconciling indeterminate writes.
pub async fn issue_locked_manager_operation_identity(
    store: &mut (impl create_store::persistence::ReservationTransaction + ?Sized),
    root_id: &SessionId,
    invocation_id: &str,
    source: OperationIdentitySource,
) -> Result<u64, IdentityIssueError> {
    let mut record = store
        .load_optional()
        .await?
        .unwrap_or_else(|| create_store::Record::new(root_id.clone()));
    if let Some(epoch) = record.outstanding_epoch_for_invocation(invocation_id, source) {
        return Ok(epoch);
    }
    let epoch = record.reserve_identity(invocation_id, source)?;
    let operation_id = OperationId::issued(&BoundOperationId::issued(invocation_id, source.into(), epoch));
    if let Err(error) = store.save(&record).await {
        let indeterminate = matches!(
            error,
            create_store::SaveError::Child(ChildStoreError::CommitIndeterminate)
        );
        if !indeterminate || !outstanding_identity_was_committed(store, &operation_id).await? {
            return Err(IdentityIssueError::Save(error));
        }
    }
    Ok(epoch)
}

/// What a hold on the root's managed children refusing means for a create.
#[must_use]
pub fn map_create_capability_error(error: SubagentControlError) -> Failure {
    Failure::execute(FailureCode::from(error))
}

/// What the writer's lock refusing means for a create.
#[must_use]
pub fn map_create_lock_error(error: create_store::LockError) -> Failure {
    Failure::execute(match error {
        create_store::LockError::Busy => FailureCode::ControlLockBusy,
        create_store::LockError::Unsupported => FailureCode::ControlLockUnsupported,
        create_store::LockError::Child(child) => FailureCode::from(child),
    })
}

/// What the record refusing to read back means for a create.
#[must_use]
pub fn map_create_load_error(error: create_store::LoadError) -> Failure {
    Failure::execute(match error {
        create_store::LoadError::Invalid | create_store::LoadError::UnsupportedSchema(_) => {
            FailureCode::ControlRecordInvalid
        }
        create_store::LoadError::TooLarge => FailureCode::ControlRecordTooLarge,
        create_store::LoadError::Child(child) => FailureCode::from(child),
    })
}

/// What the record refusing to be filed means for a create.
#[must_use]
pub fn map_create_save_error(error: create_store::SaveError) -> Failure {
    Failure::execute(match error {
        create_store::SaveError::IdentityMismatch => FailureCode::ControlRecordInvalid,
        create_store::SaveError::TooLarge(_) => FailureCode::ControlRecordTooLarge,
        create_store::SaveError::Child(child) => FailureCode::from(child),
    })
}

#[cfg(test)]
mod tests;
