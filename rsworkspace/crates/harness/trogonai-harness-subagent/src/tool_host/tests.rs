use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::{Mode as HoldMode, SessionChildCapability};
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::{ModelId, ReasoningEffort};

use crate::command::{ConfigureCommand, InspectCommand, LifecycleCommand, RelationshipCommand};
use crate::communication::{ActivityToolName, ToolActivityPhase};
use crate::configuration::Configuration;
use crate::fingerprint::OperationFingerprint;
use crate::lifecycle::{LifecycleAction, Mode};
use crate::manager::Inspection;
use crate::manager::inspection::{InspectedHistoryKind, InspectedText, WorkFailure};
use crate::name::SubagentName;
use crate::notification::{NotificationPolicy, NotificationPolicyInput};
use crate::operation::{OperationReceipt, OutcomeCode};
use crate::paging::{Cursor, PageLimit};
use crate::text::CancellationReason;

use super::*;

const ROOT: &str = "01J00000000000000000000000";
const CHILD: &str = "01J00000000000000000000001";
const SESSION_PATH: &str = "/home/p/.trogonai-agent/sessions/s1";

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a session id")
}

fn work(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

fn fingerprint() -> RequestFingerprint {
    RequestFingerprint::from_digest(ContentHash::from_bytes([0x5a; 32]))
}

fn configuration() -> Configuration {
    Configuration {
        name: SubagentName::new("research").expect("a subagent name"),
        model: None,
        effort: None,
        permission_mode: PermissionMode::Yolo,
        notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
            .expect("a notification policy"),
        access: crate::configuration::ChildAccess::Full,
        isolation: crate::configuration::ChildIsolation::Shared,
    }
}

fn create() -> CreateCommand {
    CreateCommand {
        configuration: configuration(),
        mode: Mode::Persistent,
        prompt: Some("look at the tests".to_owned()),
        permission_mode_explicit: false,
    }
}

fn defaults() -> Defaults {
    Defaults {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        provider: trogonai_harness_types::ProviderId::Gateway,
        model: ModelId::new("host/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: true,
        conversation_language: ConversationLanguage::new("pt-BR").expect("a language tag"),
    }
}

fn receipt() -> Execution {
    Execution::Receipt(OperationReceipt {
        id: work("create-op"),
        request_fingerprint: fingerprint(),
        fingerprint: OperationFingerprint::from_request(fingerprint(), None),
        code: OutcomeCode::Created,
        target_id: session(CHILD),
        generation: 1,
        event_sequence: 1,
        identity: None,
    })
}

fn inspection() -> Execution {
    Execution::Inspection(Box::new(Inspection {
        child_id: session(CHILD),
        generation: 1,
        restart_required: false,
        status: None,
        configuration: None,
        relationship_selected: false,
        parent_id: None,
        messages: Vec::new(),
        history: Vec::new(),
        history_len: None,
        history_truncated: false,
        history_error: None,
        events: Vec::new(),
        tool_activity_selected: false,
        tool_activity: Vec::new(),
        tool_activity_truncated: false,
        tool_activity_error: None,
        failure: None,
        next_cursor: None,
        worktree: None,
    }))
}

fn inspection_with_status(status: State) -> Inspection {
    Inspection {
        child_id: session(CHILD),
        generation: 1,
        restart_required: false,
        status: Some(status),
        configuration: None,
        relationship_selected: false,
        parent_id: None,
        messages: Vec::new(),
        history: Vec::new(),
        history_len: None,
        history_truncated: false,
        history_error: None,
        events: Vec::new(),
        tool_activity_selected: false,
        tool_activity: Vec::new(),
        tool_activity_truncated: false,
        tool_activity_error: None,
        failure: None,
        next_cursor: None,
        worktree: None,
    }
}

/// `history` and `tool_activity` each carry one entry so the two shapes a derive cannot
/// produce - [`InspectedText`](crate::manager::inspection::InspectedText) split under
/// `user`/`user_truncated` and `assistant`/`assistant_truncated`, and [`WorkFailure`] split
/// under `failure_work_id`/`failure_reason` - are both exercised. `messages`, `events` and
/// `configuration` are left empty or `None`, since those already have their own tests under
/// `render_message`, `render_event` and `render_configuration`.
fn richly_populated_inspection() -> Inspection {
    Inspection {
        child_id: session(CHILD),
        generation: 7,
        restart_required: true,
        status: Some(State::Running),
        configuration: None,
        relationship_selected: true,
        parent_id: Some(session("01J00000000000000000000002")),
        messages: Vec::new(),
        history: vec![InspectedHistoryTurn {
            kind: InspectedHistoryKind::Conversation,
            work_id: Some(WorkId::new("r-work").expect("a work id")),
            user: Some(InspectedText {
                text: "hi".to_owned(),
                truncated: false,
            }),
            assistant: Some(InspectedText {
                text: "hello".to_owned(),
                truncated: true,
            }),
        }],
        history_len: Some(3),
        history_truncated: true,
        history_error: Some(InspectionSourceError::Unavailable),
        events: Vec::new(),
        tool_activity_selected: true,
        tool_activity: vec![InspectedToolActivity {
            sequence: 2,
            revision: 5,
            timestamp_ms: UnixMillis::new(9000),
            work_id: Some(work("s-work")),
            tool_name: ActivityToolName::new("bash").expect("a tool name"),
            phase: ToolActivityPhase::Succeeded,
        }],
        tool_activity_truncated: true,
        tool_activity_error: Some(InspectionSourceError::Invalid),
        failure: Some(WorkFailure {
            work_item_id: work("t-work"),
            reason: CancellationReason::new("out of budget").expect("a cancellation reason"),
        }),
        next_cursor: Some(Cursor {
            generation: 4,
            offset: 12,
        }),
        worktree: None,
    }
}

fn held() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    block_on(SessionChildCapability::init_subagent_control(
        root as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

#[test]
fn a_create_names_no_child_and_a_milestone_names_the_caller() {
    assert_eq!(command_target(&Command::Create(create())), None);
    assert_eq!(
        command_target(&Command::Message(MessageCommand::Milestone {
            name: SubagentName::new("halfway").expect("a milestone name"),
        })),
        None
    );
    assert_eq!(
        command_target(&Command::Message(MessageCommand::Send {
            id: session(CHILD),
            content: "carry on".to_owned(),
        })),
        Some(&session(CHILD))
    );
    assert_eq!(
        command_target(&Command::Lifecycle(LifecycleCommand {
            id: session(CHILD),
            action: LifecycleAction::Cancel,
        })),
        Some(&session(CHILD))
    );
}

#[test]
fn only_a_race_makes_a_relationship_continuation_worth_reloading() {
    for racing in [
        DurableError::LockBusy,
        DurableError::StoreUnavailable,
        DurableError::CommitIndeterminate,
    ] {
        assert!(relationship_continuation_load_retryable(racing));
    }
    for decided in [
        DurableError::ChildNotAttached,
        DurableError::RelationshipCycle,
        DurableError::GraphTooDeep,
        DurableError::InvalidRequest,
        DurableError::RequestConflict,
        DurableError::RequestResolved,
        DurableError::LockUnsupported,
        DurableError::CapacityExceeded,
    ] {
        assert!(!relationship_continuation_load_retryable(decided));
    }
}

#[test]
fn an_inspection_retires_its_identity_the_way_a_stable_failure_does() {
    assert_eq!(
        operation_identity_resolution(&Ok(receipt())),
        IdentityResolution::Receipt
    );
    assert_eq!(
        operation_identity_resolution(&Ok(inspection())),
        IdentityResolution::StableFailure
    );
    assert_eq!(
        operation_identity_resolution(&Err(Failure::execute(FailureCode::ControlCommitIndeterminate))),
        IdentityResolution::CommitIndeterminate
    );
    assert_eq!(
        operation_identity_resolution(&Err(Failure::execute(FailureCode::ControlLockBusy))),
        IdentityResolution::RetryableFailure
    );
    assert_eq!(
        operation_identity_resolution(&Err(Failure::execute(FailureCode::InvalidState))),
        IdentityResolution::StableFailure
    );
}

#[test]
fn an_unadmitted_identity_hears_that_it_expired_rather_than_why_it_failed() {
    let rewritten = normalize_retired_result(false, Err(Failure::execute(FailureCode::RelationshipCycle)));

    assert_eq!(rewritten, Err(Failure::execute(FailureCode::OperationReplayExpired)));
}

#[test]
fn an_admitted_identity_hears_the_reason_its_command_actually_failed() {
    let kept = normalize_retired_result(true, Err(Failure::execute(FailureCode::RelationshipCycle)));

    assert_eq!(kept, Err(Failure::execute(FailureCode::RelationshipCycle)));
}

#[test]
fn a_retired_identity_that_may_still_retry_is_told_to_retry() {
    let kept = normalize_retired_result(false, Err(Failure::execute(FailureCode::ControlLockBusy)));

    assert_eq!(kept, Err(Failure::execute(FailureCode::ControlLockBusy)));
}

#[test]
fn a_refusal_that_already_says_the_identity_is_gone_is_left_alone() {
    for already in [FailureCode::OperationConflict, FailureCode::OperationReplayExpired] {
        assert_eq!(
            normalize_retired_result(false, Err(Failure::execute(already))),
            Err(Failure::execute(already))
        );
    }
}

#[test]
fn a_command_that_succeeded_is_never_rewritten_as_expired() {
    assert_eq!(
        operation_identity_resolution(&normalize_retired_result(false, Ok(receipt()))),
        IdentityResolution::Receipt
    );
}

#[test]
fn a_detach_is_never_put_to_anybody_for_approval() {
    assert_eq!(
        relationship_approval_label(RelationshipAction::Attach),
        Some("Attach existing subagent")
    );
    assert_eq!(
        relationship_approval_label(RelationshipAction::Reparent),
        Some("Reparent subagent")
    );
    assert_eq!(relationship_approval_label(RelationshipAction::Detach), None);
}

#[test]
fn an_approval_intent_carries_the_action_and_the_approval_to_ask_about() {
    let encoded = encode_relationship_approval_intent(
        &work("attach-op"),
        &RelationshipCommand {
            action: RelationshipAction::Attach,
            id: session(CHILD),
            parent_id: Some(session(ROOT)),
        },
        4096,
    );

    assert_eq!(
        encoded,
        concat!(
            r#"{"ok":true,"operation_id":"attach-op","child_id":"01J00000000000000000000001""#,
            r#","status":"awaiting_approval","error_code":null,"retryable":false"#,
            r#","requested":{"action":"attach","approval_id":"attach-op"},"cursor":null}"#
        )
    );
}

#[test]
fn an_approval_intent_too_large_to_hand_back_becomes_a_refusal_about_nobody() {
    let encoded = encode_relationship_approval_intent(
        &work("attach-op"),
        &RelationshipCommand {
            action: RelationshipAction::Attach,
            id: session(CHILD),
            parent_id: Some(session(ROOT)),
        },
        32,
    );

    assert_eq!(
        encoded,
        concat!(
            r#"{"ok":false,"operation_id":"attach-op","child_id":null,"status":"rejected""#,
            r#","error_code":"result_too_large","retryable":false,"requested":null"#,
            r#","cursor":null}"#
        )
    );
}

#[test]
fn a_refusal_that_fits_keeps_the_child_it_was_about() {
    let encoded = bounded_failure(
        &work("attach-op"),
        Some(&session(CHILD)),
        "relationship_cycle",
        false,
        4096,
    );

    assert_eq!(
        encoded,
        concat!(
            r#"{"ok":false,"operation_id":"attach-op","child_id":"01J00000000000000000000001""#,
            r#","status":"rejected","error_code":"relationship_cycle","retryable":false"#,
            r#","requested":null,"cursor":null}"#
        )
    );
}

#[test]
fn a_refusal_replaced_for_size_keeps_saying_whether_a_retry_could_help() {
    let encoded = bounded_failure(&work("attach-op"), Some(&session(CHILD)), "control_lock_busy", true, 32);

    assert!(encoded.contains(r#""error_code":"result_too_large""#));
    assert!(encoded.contains(r#""retryable":true"#));
    assert!(encoded.contains(r#""child_id":null"#));
}

#[test]
fn defaults_fill_only_what_the_create_left_open() {
    let mut asked = create();
    asked.configuration.model = Some(ModelId::new("asked/for").expect("a model name"));
    apply_create_defaults(&mut asked, &defaults());

    assert_eq!(
        asked.configuration.model,
        Some(ModelId::new("asked/for").expect("a model name"))
    );
    assert_eq!(asked.configuration.effort, Some(ReasoningEffort::Auto));

    let mut silent = create();
    apply_create_defaults(&mut silent, &defaults());

    assert_eq!(
        silent.configuration.model,
        Some(ModelId::new("host/default").expect("a model name"))
    );
}

#[test]
fn a_fresh_child_starts_on_the_host_language_and_the_hosts_fast_mode() {
    let state = fresh_child_state(
        session(CHILD),
        WorkspaceRoot::new("/work").expect("an absolute root"),
        &create(),
        &defaults(),
        UnixMillis::new(1_700_000_000_000),
    );

    assert_eq!(state.id, session(CHILD));
    assert_eq!(state.origin_workspace_root, state.workspace_root);
    assert_eq!(state.created_at, state.updated_at);
    assert_eq!(state.created_at.as_millis(), 1_700_000_000_000);
    assert_eq!(state.conversation_language.as_str(), "pt-BR");
    assert_eq!(state.preferences.model.as_str(), "host/default");
    assert!(state.preferences.fast_mode);
    assert!(state.history.turns().is_empty());
}

#[test]
fn a_create_that_named_a_model_starts_the_child_on_that_model() {
    let mut asked = create();
    asked.configuration.model = Some(ModelId::new("asked/for").expect("a model name"));

    let state = fresh_child_state(
        session(CHILD),
        WorkspaceRoot::new("/work").expect("an absolute root"),
        &asked,
        &defaults(),
        UnixMillis::new(1),
    );

    assert_eq!(state.preferences.model.as_str(), "asked/for");
}

#[test]
fn only_what_a_person_typed_becomes_a_root_user_request() {
    assert_eq!(
        human_queued_root_user_message(&Command::Create(create())),
        Some("look at the tests")
    );
    assert_eq!(
        human_queued_root_user_message(&Command::Message(MessageCommand::Send {
            id: session(CHILD),
            content: "carry on".to_owned(),
        })),
        Some("carry on")
    );
    assert_eq!(
        human_queued_root_user_message(&Command::Configure(ConfigureCommand {
            id: session(CHILD),
            name: None,
            model: None,
            effort: None,
            permission_mode: None,
            notifications: None,
        })),
        None
    );
    assert_eq!(
        human_queued_root_user_message(&Command::Inspect(InspectCommand {
            id: session(CHILD),
            sections: Vec::new(),
            cursor: None,
            limit: PageLimit::default(),
            wait: None,
        })),
        None
    );
}

#[test]
fn a_command_nobody_typed_carries_no_root_user_context() {
    let none = build_human_queued_root_user_context(&Command::Lifecycle(LifecycleCommand {
        id: session(CHILD),
        action: LifecycleAction::Cancel,
    }))
    .expect("a command with nothing to build from");

    assert!(none.is_none());

    let context = build_human_queued_root_user_context(&Command::Create(create()))
        .expect("a request that fits the budget")
        .expect("a create carrying a prompt");

    assert_eq!(context.current_request(), "look at the tests");
}

#[test]
fn a_reservation_counts_as_committed_only_when_the_ask_and_the_child_both_match() {
    let mut capability = held();
    let mut store = create_store::Store::new(&mut capability, session(ROOT));
    let mut record = create_store::Record::new(session(ROOT));
    record
        .append(create_store::Entry {
            operation_id: work("create-op"),
            request_fingerprint: fingerprint(),
            child_id: session(CHILD),
        })
        .expect("a record with room for one create");
    block_on(store.save(&record)).expect("a record trogonai may file");

    let matched = block_on(reservation_was_committed(
        &mut store,
        &work("create-op"),
        &fingerprint(),
        &session(CHILD),
    ))
    .expect("a record trogonai may read back");
    let other_child = block_on(reservation_was_committed(
        &mut store,
        &work("create-op"),
        &fingerprint(),
        &session("01J00000000000000000000002"),
    ))
    .expect("a record trogonai may read back");
    let other_ask = block_on(reservation_was_committed(
        &mut store,
        &work("create-op"),
        &RequestFingerprint::from_digest(ContentHash::from_bytes([0x11; 32])),
        &session(CHILD),
    ))
    .expect("a record trogonai may read back");

    assert!(matched);
    assert!(!other_child);
    assert!(!other_ask);
}

#[test]
fn a_root_that_has_filed_nothing_holds_nothing_and_owes_nothing() {
    let mut capability = held();
    let mut store = create_store::Store::new(&mut capability, session(ROOT));

    let outstanding = block_on(outstanding_identity_was_committed(&mut store, &work("create-op")))
        .expect("a root that has filed nothing");
    let completed = block_on(outstanding_identity_completion_was_committed(
        &mut store,
        &work("create-op"),
    ))
    .expect("a root that has filed nothing");

    assert!(!outstanding);
    assert!(completed);
}

#[test]
fn the_same_invocation_takes_the_same_issuance_twice() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut capability = held();
    let mut store = create_store::Store::new(&mut capability, session(ROOT));

    let first = block_on(issue_manager_operation_identity(
        &mut store,
        &session(ROOT),
        "one-invocation",
        OperationIdentitySource::Human,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("an issuance for a root that may write");
    let again = block_on(issue_manager_operation_identity(
        &mut store,
        &session(ROOT),
        "one-invocation",
        OperationIdentitySource::Human,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("the issuance the first call already took");
    let other = block_on(issue_manager_operation_identity(
        &mut store,
        &session(ROOT),
        "another-invocation",
        OperationIdentitySource::Human,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("an issuance of its own");

    assert_eq!(first, again);
    assert_ne!(first, other);
}

#[test]
fn an_issued_reservation_is_outstanding_until_somebody_settles_it() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let mut capability = held();
    let mut store = create_store::Store::new(&mut capability, session(ROOT));

    let epoch = block_on(issue_manager_operation_identity(
        &mut store,
        &session(ROOT),
        "one-invocation",
        OperationIdentitySource::Model,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("an issuance for a root that may write");
    let operation_id =
        work(&BoundOperationId::issued("one-invocation", OperationIdentitySource::Model.into(), epoch).to_string());

    let outstanding = block_on(outstanding_identity_was_committed(&mut store, &operation_id))
        .expect("a record trogonai may read back");
    let completed = block_on(outstanding_identity_completion_was_committed(&mut store, &operation_id))
        .expect("a record trogonai may read back");

    assert!(outstanding);
    assert!(!completed);
}

#[test]
fn a_busy_lock_is_the_only_create_refusal_worth_another_attempt() {
    assert_eq!(
        map_create_lock_error(create_store::LockError::Busy),
        Failure {
            code: FailureCode::ControlLockBusy,
            retryable: true,
        }
    );
    assert_eq!(
        map_create_lock_error(create_store::LockError::Unsupported),
        Failure {
            code: FailureCode::ControlLockUnsupported,
            retryable: false,
        }
    );
    assert_eq!(
        map_create_load_error(create_store::LoadError::UnsupportedSchema(9)),
        Failure {
            code: FailureCode::ControlRecordInvalid,
            retryable: false,
        }
    );
    assert_eq!(
        map_create_load_error(create_store::LoadError::TooLarge),
        Failure {
            code: FailureCode::ControlRecordTooLarge,
            retryable: false,
        }
    );
    assert_eq!(
        map_create_save_error(create_store::SaveError::IdentityMismatch),
        Failure {
            code: FailureCode::ControlRecordInvalid,
            retryable: false,
        }
    );
}

#[test]
fn a_write_whose_landing_is_unknown_is_a_create_refusal_worth_another_attempt() {
    assert_eq!(
        map_create_save_error(create_store::SaveError::Child(ChildStoreError::CommitIndeterminate)),
        Failure {
            code: FailureCode::ControlCommitIndeterminate,
            retryable: true,
        }
    );
}

#[test]
fn a_session_nobody_may_reach_is_a_create_refusal_about_the_session() {
    assert_eq!(
        map_create_capability_error(SubagentControlError::StoreUnavailable),
        Failure {
            code: FailureCode::StoreFailure,
            retryable: false,
        }
    );
}

fn receipt_with_code(code: OutcomeCode) -> OperationReceipt {
    let Execution::Receipt(mut receipt) = receipt() else {
        panic!("receipt() builds a receipt")
    };
    receipt.code = code;
    receipt
}

#[test]
fn a_receipt_is_reported_under_its_own_outcome_code() {
    let json = encode_result(&work("q-call"), &Ok(receipt()), 10_000, false);
    assert_eq!(
        json,
        concat!(
            "{\"ok\":true,\"operation_id\":\"q-call\",\"child_id\":",
            "\"01J00000000000000000000001\",\"status\":\"created\",",
            "\"error_code\":null,\"retryable\":false,\"requested\":",
            "{\"outcome\":\"created\",\"generation\":1,\"event_sequence\":1,",
            "\"next\":\"Its reports reach you on their own once this call returns; ",
            "don't poll with inspect or a shell sleep.\"},",
            "\"cursor\":null}"
        )
    );
}

#[test]
fn only_a_create_or_send_receipt_tells_the_model_what_comes_next() {
    for code in [
        OutcomeCode::Created,
        OutcomeCode::MessageQueued,
        OutcomeCode::RelationshipChanged,
        OutcomeCode::Configured,
        OutcomeCode::LifecycleChanged,
        OutcomeCode::MilestoneEmitted,
    ] {
        let json = encode_result(
            &work("hint-call"),
            &Ok(Execution::Receipt(receipt_with_code(code))),
            10_000,
            false,
        );
        let answer: serde_json::Value = serde_json::from_str(&json).expect("the receipt is JSON");
        assert_eq!(
            answer["requested"].get("next").and_then(|next| next.as_str()),
            code.guidance(),
            "{json}"
        );
        assert_eq!(
            code.guidance().is_some(),
            matches!(code, OutcomeCode::Created | OutcomeCode::MessageQueued),
            "{json}"
        );
    }
}

#[test]
fn a_failure_is_reported_as_rejected_under_its_own_code() {
    let failure = Failure {
        code: FailureCode::StaleGeneration,
        retryable: true,
    };
    let json = encode_result(&work("z-call"), &Err(failure), 10_000, false);
    assert_eq!(
        json,
        concat!(
            "{\"ok\":false,\"operation_id\":\"z-call\",\"child_id\":null,",
            "\"status\":\"rejected\",\"error_code\":\"stale_generation\",",
            "\"retryable\":true,\"requested\":null,\"cursor\":null}"
        )
    );
}

#[test]
fn a_receipt_too_large_to_carry_is_replaced_but_keeps_its_child() {
    let result = Ok(Execution::Receipt(receipt_with_code(OutcomeCode::MessageQueued)));
    let full = encode_result(&work("call-3"), &result, 10_000, false);
    let bounded = encode_result(&work("call-3"), &result, 1, false);

    assert!(
        bounded.len() < full.len(),
        "a bound worth testing has to actually be tighter than the full document"
    );
    assert_eq!(
        bounded,
        concat!(
            "{\"ok\":false,\"operation_id\":\"call-3\",\"child_id\":",
            "\"01J00000000000000000000001\",\"status\":\"rejected\",",
            "\"error_code\":\"result_too_large\",\"retryable\":true,",
            "\"requested\":null,\"cursor\":null}"
        ),
        "an overflow retry must preserve the child identifier found by the first attempt"
    );
}

#[test]
fn an_inspection_is_rendered_field_for_field_against_manager_zigs_inspection() {
    let result = Ok(Execution::Inspection(Box::new(richly_populated_inspection())));
    let json = encode_result(&work("call-4"), &result, 10_000, false);
    assert_eq!(
        json,
        concat!(
            "{\"ok\":true,\"operation_id\":\"call-4\",\"child_id\":",
            "\"01J00000000000000000000001\",\"status\":\"running\",",
            "\"error_code\":null,\"retryable\":false,\"requested\":",
            "{\"child_id\":\"01J00000000000000000000001\",\"generation\":7,",
            "\"restart_required\":true,\"status\":\"running\",\"configuration\":null,",
            "\"relationship_selected\":true,\"parent_id\":",
            "\"01J00000000000000000000002\",\"messages\":[],\"history\":[",
            "{\"kind\":\"conversation\",\"work_id\":\"r-work\",\"user\":\"hi\",",
            "\"assistant\":\"hello\",\"user_truncated\":false,",
            "\"assistant_truncated\":true}],\"history_len\":3,",
            "\"history_truncated\":true,\"history_error\":\"unavailable\",",
            "\"events\":[],\"tool_activity_selected\":true,\"tool_activity\":[",
            "{\"sequence\":2,\"revision\":5,\"timestamp_ms\":9000,",
            "\"work_id\":\"s-work\",\"tool_name\":\"bash\",\"phase\":\"succeeded\"}],",
            "\"tool_activity_truncated\":true,\"tool_activity_error\":\"invalid\",",
            "\"failure_work_id\":\"t-work\",\"failure_reason\":\"out of budget\",",
            "\"next_cursor\":\"v1:4:12\"},\"cursor\":\"v1:4:12\"}"
        ),
        "inspection serialization preserves field order and the separate text, truncation, and work-failure fields"
    );
}

#[test]
fn an_inspection_reports_settled_state_as_its_status() {
    let result = Ok(Execution::Inspection(Box::new(inspection_with_status(State::Running))));
    let json = encode_result(&work("call-5"), &result, 10_000, false);
    assert_eq!(
        json,
        concat!(
            "{\"ok\":true,\"operation_id\":\"call-5\",\"child_id\":",
            "\"01J00000000000000000000001\",\"status\":\"running\",",
            "\"error_code\":null,\"retryable\":false,\"requested\":",
            "{\"child_id\":\"01J00000000000000000000001\",\"generation\":1,",
            "\"restart_required\":false,\"status\":\"running\",\"configuration\":null,",
            "\"relationship_selected\":false,\"parent_id\":null,\"messages\":[],",
            "\"history\":[],\"history_len\":null,\"history_truncated\":false,",
            "\"history_error\":null,\"events\":[],\"tool_activity_selected\":false,",
            "\"tool_activity\":[],\"tool_activity_truncated\":false,",
            "\"tool_activity_error\":null,\"failure_work_id\":null,",
            "\"failure_reason\":null,\"next_cursor\":null},",
            "\"cursor\":null}"
        )
    );
}

#[test]
fn a_wait_timed_out_inspection_is_reported_under_that_status_instead_of_settled() {
    let result = Ok(Execution::Inspection(Box::new(inspection_with_status(State::Running))));
    let json = encode_result(&work("call-6"), &result, 10_000, true);
    assert_eq!(
        json,
        concat!(
            "{\"ok\":true,\"operation_id\":\"call-6\",\"child_id\":",
            "\"01J00000000000000000000001\",\"status\":\"wait_timed_out\",",
            "\"error_code\":null,\"retryable\":false,\"requested\":",
            "{\"child_id\":\"01J00000000000000000000001\",\"generation\":1,",
            "\"restart_required\":false,\"status\":\"running\",\"configuration\":null,",
            "\"relationship_selected\":false,\"parent_id\":null,\"messages\":[],",
            "\"history\":[],\"history_len\":null,\"history_truncated\":false,",
            "\"history_error\":null,\"events\":[],\"tool_activity_selected\":false,",
            "\"tool_activity\":[],\"tool_activity_truncated\":false,",
            "\"tool_activity_error\":null,\"failure_work_id\":null,",
            "\"failure_reason\":null,\"next_cursor\":null},",
            "\"cursor\":null}"
        ),
        "a wait timeout changes the outer status while requested retains the child settled status"
    );
}
