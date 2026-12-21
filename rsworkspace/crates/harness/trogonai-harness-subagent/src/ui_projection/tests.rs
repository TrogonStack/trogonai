use std::num::NonZeroU32;

use std::sync::Arc;

use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{InterruptedHistoryTurn, UnixMillis, UserTurn};

use futures_executor::block_on;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Timer};
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{
    DurableSessionPreferences, DurableSessionState, INDEX_FILE, SessionIndex, WorkspaceRoot,
};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile};

use super::*;
use crate::approval_registry::{PersistedApproval, PersistenceError, RelationshipRegistration};
use crate::communication::{
    ActivityToolName, ApprovalInput, ApprovalResponse, DeliveryContent, DeliveryInput, IdentityFingerprint,
    Invalidation, PreparedFingerprint, ToolActivity, ToolActivityPhase,
};
use crate::control_store::Record;
use crate::name::SubagentName;

fn work(source_id: &str, id: &str) -> QueuedMessage {
    QueuedMessage::new(
        OperationId::new(id).expect("a valid operation id"),
        SessionId::new(source_id).expect("a valid session id"),
        "content".to_owned(),
        UnixMillis::new(1),
    )
}

fn manager_issued_id(raw: &str) -> String {
    let hex_tag: String = raw.bytes().map(|byte| format!("{byte:02x}")).collect();
    format!("trogonaiop:2:h:1:{hex_tag:a>64}")
}

#[test]
fn cancellation_capability_gives_external_ownership_precedence() {
    assert_eq!(
        cancellation_capability(State::Idle, true),
        CancellationCapability::ExternalOwner
    );
    assert_eq!(
        cancellation_capability(State::Queued, true),
        CancellationCapability::ExternalOwner
    );
    assert_eq!(
        cancellation_capability(State::Queued, false),
        CancellationCapability::Available
    );
    assert_eq!(
        cancellation_capability(State::Running, false),
        CancellationCapability::Available
    );
    assert_eq!(
        cancellation_capability(State::AwaitingApproval, false),
        CancellationCapability::Available
    );
    assert_eq!(
        cancellation_capability(State::Interrupted, false),
        CancellationCapability::Available
    );
    assert_eq!(
        cancellation_capability(State::Idle, false),
        CancellationCapability::Inactive
    );
    assert_eq!(
        cancellation_capability(State::Archived, false),
        CancellationCapability::Inactive
    );
}

#[test]
fn resolve_turn_source_with_no_work_id_is_ordinary_human() {
    assert_eq!(resolve_turn_source(None, &[]), TurnSource::OrdinaryHuman);
}

#[test]
fn resolve_turn_source_finds_the_source_among_live_messages() {
    let id = manager_issued_id("live");
    let work_id = WorkId::new(id.clone()).expect("a valid work id");
    let messages = [work("child-a", &id)];

    let resolved = resolve_turn_source(Some(&work_id), &messages);
    assert_eq!(
        resolved,
        TurnSource::ManagerSource {
            source_id: Some(SessionId::new("child-a").expect("a valid session id")),
            identity_source: Some(OperationIdentitySource::Human),
        }
    );
}

#[test]
fn resolve_turn_source_falls_back_to_bound_identity_with_no_source() {
    let id = manager_issued_id("gone");
    let work_id = WorkId::new(id).expect("a valid work id");

    let resolved = resolve_turn_source(Some(&work_id), &[]);
    assert_eq!(
        resolved,
        TurnSource::ManagerSource {
            source_id: None,
            identity_source: Some(OperationIdentitySource::Human),
        }
    );
}

#[test]
fn resolve_turn_source_is_unavailable_when_the_work_id_does_not_parse() {
    let work_id = WorkId::new("not-a-bound-id").expect("a valid work id");
    assert_eq!(resolve_turn_source(Some(&work_id), &[]), TurnSource::Unavailable);
}

#[test]
fn dupe_bounded_truncates_on_a_character_boundary() {
    let text = "x".repeat(MAX_SUMMARY_BYTES - 1) + "\u{00e9}\u{00e9}";
    let truncated = dupe_bounded(&text);
    assert!(truncated.len() <= MAX_SUMMARY_BYTES);
    assert!(text.starts_with(&truncated));
}

#[test]
fn dupe_bounded_leaves_short_text_untouched() {
    assert_eq!(dupe_bounded("short"), "short");
}

#[test]
fn delivery_matches_work_requires_both_sides_present_and_equal() {
    let delivery = sample_delivery(Some(
        OperationId::new("trogonaiop:2:h:1:".to_owned() + &"a".repeat(64)).expect("a valid id"),
    ));
    assert!(delivery_matches_work(
        &delivery,
        Some(("trogonaiop:2:h:1:".to_owned() + &"a".repeat(64)).as_str())
    ));
    assert!(!delivery_matches_work(&delivery, None));
    assert!(!delivery_matches_work(&delivery, Some("something-else")));

    let no_work = sample_delivery(None);
    assert!(!delivery_matches_work(&no_work, Some("anything")));
}

fn sample_delivery(work_id: Option<OperationId>) -> Delivery {
    Delivery {
        sequence: 1,
        revision: 1,
        id: OperationId::new("trogonaiop:2:h:1:".to_owned() + &"b".repeat(64)).expect("a valid id"),
        source_id: SessionId::new("child").expect("a valid session id"),
        target_id: SessionId::new("parent").expect("a valid session id"),
        work_id,
        operation_id: None,
        timestamp_ms: UnixMillis::new(1),
        payload: DeliveryPayload::Milestone(
            crate::name::SubagentName::new("milestone").expect("a valid milestone name"),
        ),
    }
}

#[test]
fn activity_summary_projects_every_payload_kind() {
    assert_eq!(
        activity_summary(&DeliveryPayload::Message(
            DeliveryContent::new("hello").expect("bounded text")
        )),
        "hello"
    );
    assert_eq!(
        activity_summary(&DeliveryPayload::Terminal(
            crate::communication::TerminalState::Completed
        )),
        "state: completed"
    );
    assert_eq!(
        activity_summary(&DeliveryPayload::Interval {
            state: State::Running,
            coalesced_ticks: NonZeroU32::new(3).expect("a nonzero tick count"),
        }),
        "state: running (3 coalesced updates)"
    );
    assert_eq!(
        activity_summary(&DeliveryPayload::ToolActivity(ToolActivity {
            tool_name: ActivityToolName::new("herdr.read").expect("bounded text"),
            phase: ToolActivityPhase::Succeeded,
        })),
        "herdr.read: succeeded"
    );
}

#[test]
fn history_contains_work_id_is_pure_and_finds_nothing_in_an_empty_history() {
    assert!(!history_contains_work_id(&[], "anything"));
}

#[test]
fn project_child_messages_drops_delivered_and_terminal_messages() {
    let delivered = manager_issued_id("delivered");
    let mut pending = work("child", &manager_issued_id("pending"));
    pending.status = QueueStatus::Pending;
    let mut completed = work("child", &manager_issued_id("completed"));
    completed.status = QueueStatus::Completed;
    let delivered_message = work("child", &delivered);
    let turns = [HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(
        UserTurn {
            work_id: Some(WorkId::new(delivered).expect("a valid work id")),
            ..UserTurn::new("delivered already")
        },
    )))];

    let projected = project_child_messages(&turns, &[pending.clone(), completed, delivered_message]);
    assert_eq!(projected.len(), 1);
    assert_eq!(projected[0].id, pending.id);
}

#[test]
fn project_child_messages_keeps_only_the_newest_when_over_the_bound() {
    let messages: Vec<QueuedMessage> = (0..MAX_CHILD_MESSAGES + 3)
        .map(|index| {
            let mut message = work("child", &manager_issued_id(&format!("m{index}")));
            message.status = QueueStatus::Pending;
            message
        })
        .collect();

    let projected = project_child_messages(&[], &messages);
    assert_eq!(projected.len(), MAX_CHILD_MESSAGES);
    assert_eq!(projected[0].id, messages[3].id);
    assert_eq!(projected[MAX_CHILD_MESSAGES - 1].id, messages[messages.len() - 1].id);
}

#[test]
fn attach_candidate_relationship_action_reflects_the_current_parent() {
    let root_id = SessionId::new("root").expect("a valid session id");
    let other_id = SessionId::new("other").expect("a valid session id");
    let base = AttachCandidate {
        session_id: SessionId::new("child").expect("a valid session id"),
        title: None,
        workspace_root: None,
        preview: None,
        updated_at_ms: UnixMillis::new(1),
        history_len: 0,
        control_present: false,
        parent_id: None,
        state: None,
        generation: 0,
        external_busy: false,
        eligible: true,
        failure: None,
    };

    assert_eq!(
        base.relationship_action(&root_id),
        crate::command::RelationshipAction::Attach
    );
    assert_eq!(
        AttachCandidate {
            parent_id: Some(root_id.clone()),
            ..base.clone()
        }
        .relationship_action(&root_id),
        crate::command::RelationshipAction::Detach
    );
    assert_eq!(
        AttachCandidate {
            parent_id: Some(other_id),
            ..base
        }
        .relationship_action(&root_id),
        crate::command::RelationshipAction::Reparent
    );
}

#[test]
fn attach_candidate_busy_prefers_external_ownership() {
    let base = AttachCandidate {
        session_id: SessionId::new("child").expect("a valid session id"),
        title: None,
        workspace_root: None,
        preview: None,
        updated_at_ms: UnixMillis::new(1),
        history_len: 0,
        control_present: false,
        parent_id: None,
        state: Some(State::Idle),
        generation: 0,
        external_busy: true,
        eligible: true,
        failure: None,
    };
    assert!(base.busy());

    let running = AttachCandidate {
        external_busy: false,
        state: Some(State::Running),
        ..base.clone()
    };
    assert!(running.busy());

    let idle = AttachCandidate {
        external_busy: false,
        state: Some(State::Idle),
        ..base
    };
    assert!(!idle.busy());
}

fn sample_history_page(next_cursor: Option<&str>) -> HistoryPage {
    HistoryPage {
        session_id: SessionId::new("child").expect("a valid session id"),
        revision_ms: UnixMillis::new(1),
        history_len: 0,
        turns: Vec::new(),
        next_cursor: next_cursor.map(str::to_owned),
    }
}

fn sample_page(next_cursor: Option<&str>) -> ChildChatPage {
    ChildChatPage {
        history: sample_history_page(next_cursor),
        sources: Vec::new(),
    }
}

#[test]
fn child_chat_page_cache_evicts_the_newest_page_once_full() {
    let mut cache = ChildChatPageCache::new();
    cache.reset_newest(sample_page(Some("cursor-0")));
    assert!(cache.has_newest());
    assert_eq!(cache.pages().len(), 1);

    for index in 1..MAX_CHILD_HISTORY_PAGES {
        cache.add_older(sample_page(Some(&format!("cursor-{index}"))));
    }
    assert_eq!(cache.pages().len(), MAX_CHILD_HISTORY_PAGES);
    assert!(cache.has_newest());

    cache.add_older(sample_page(Some("cursor-oldest")));
    assert_eq!(cache.pages().len(), MAX_CHILD_HISTORY_PAGES);
    assert!(!cache.has_newest());
    assert_eq!(cache.older_cursor(), Some("cursor-oldest"));
}

#[test]
fn child_chat_page_cache_replace_newest_does_nothing_without_the_live_page() {
    let mut cache = ChildChatPageCache::new();
    cache.replace_newest(sample_page(None));
    assert!(cache.pages().is_empty());

    cache.reset_newest(sample_page(Some("cursor-0")));
    cache.replace_newest(sample_page(Some("cursor-1")));
    assert_eq!(cache.pages().len(), 1);
    assert_eq!(cache.older_cursor(), Some("cursor-1"));
}

#[test]
fn map_control_load_error_matches_the_contract_mapping() {
    assert_eq!(
        map_control_load_error(&control_store::LoadError::NotFound),
        DegradedReason::SessionUnavailable
    );
    assert_eq!(
        map_control_load_error(&control_store::LoadError::Invalid),
        DegradedReason::InvalidRecord
    );
    assert_eq!(
        map_control_load_error(&control_store::LoadError::UnsupportedSchema(1)),
        DegradedReason::InvalidRecord
    );
    assert_eq!(
        map_control_load_error(&control_store::LoadError::TooLarge),
        DegradedReason::RecordTooLarge
    );
    assert_eq!(
        map_control_load_error(&control_store::LoadError::Child(
            trogonai_harness_session::child_store::ChildStoreError::PathUnsafe
        )),
        DegradedReason::PathUnsafe
    );
    assert_eq!(
        map_control_load_error(&control_store::LoadError::Child(
            trogonai_harness_session::child_store::ChildStoreError::LockBusy
        )),
        DegradedReason::StoreFailure
    );
}

#[test]
fn map_load_error_matches_the_contract_mapping() {
    assert_eq!(
        map_load_error(&communication_store::LoadError::NotFound),
        DegradedReason::SessionUnavailable
    );
    assert_eq!(
        map_load_error(&communication_store::LoadError::Invalid),
        DegradedReason::InvalidRecord
    );
    assert_eq!(
        map_load_error(&communication_store::LoadError::TooLarge),
        DegradedReason::RecordTooLarge
    );
}

#[test]
fn map_open_error_matches_the_contract_mapping() {
    assert_eq!(
        map_open_error(&SubagentControlError::Open(SessionOpenError::NotFound)),
        DegradedReason::SessionUnavailable
    );
    assert_eq!(
        map_open_error(&SubagentControlError::Candidate(
            trogonai_harness_session::discovery::CandidateError::UnsupportedSchema
        )),
        DegradedReason::SessionUnavailable
    );
    assert_eq!(
        map_open_error(&SubagentControlError::Open(SessionOpenError::PathUnsafe)),
        DegradedReason::PathUnsafe
    );
    assert_eq!(
        map_open_error(&SubagentControlError::Open(SessionOpenError::PermissionsUnsupported)),
        DegradedReason::PathUnsafe
    );
    assert_eq!(
        map_open_error(&SubagentControlError::ChildStore(
            trogonai_harness_session::child_store::ChildStoreError::PathUnsafe
        )),
        DegradedReason::PathUnsafe
    );
    assert_eq!(
        map_open_error(&SubagentControlError::ChildStore(
            trogonai_harness_session::child_store::ChildStoreError::LockBusy
        )),
        DegradedReason::StoreFailure
    );
    assert_eq!(
        map_open_error(&SubagentControlError::Open(SessionOpenError::AlreadyExists)),
        DegradedReason::StoreFailure
    );
    assert_eq!(
        map_open_error(&SubagentControlError::StoreUnavailable),
        DegradedReason::StoreFailure
    );
}

fn tree_node(child_id: &str, parent_id: &str) -> TreeNode {
    TreeNode {
        child_id: SessionId::new(child_id).expect("a valid session id"),
        parent_id: SessionId::new(parent_id).expect("a valid session id"),
        name: "configured child".to_owned(),
        mode: Mode::Persistent,
        state: State::Idle,
        generation: 1,
        depth: 0,
        relationship_issue: None,
    }
}

#[test]
fn init_node_reads_the_tree_and_defaults_everything_else() {
    let node = init_node(tree_node("child-id", "root-id"), false);
    assert_eq!(
        node,
        Node {
            child_id: SessionId::new("child-id").expect("a valid session id"),
            parent_id: SessionId::new("root-id").expect("a valid session id"),
            name: "configured child".to_owned(),
            mode: Mode::Persistent,
            state: State::Idle,
            generation: 1,
            depth: 0,
            relationship_issue: None,
            configuration: None,
            external_busy: false,
            unread_count: 0,
            unread_truncated: false,
            through_sequence: 0,
            stale: false,
            degraded: None,
            failure_reason: None,
            activity: Vec::new(),
            approvals: Vec::new(),
        }
    );
}

#[test]
fn init_node_carries_external_busy_and_relationship_issue_through() {
    let mut source = tree_node("child-id", "root-id");
    source.relationship_issue = Some(TreeRelationshipIssue::MissingParent);
    let node = init_node(source, true);
    assert!(node.external_busy);
    assert_eq!(node.relationship_issue, Some(TreeRelationshipIssue::MissingParent));
}

fn work_transition(sequence: u64, work_item_id: &str, current: QueueStatus, reason: Option<&str>) -> Event {
    Event {
        sequence,
        revision: sequence,
        id: OperationId::new(format!("e{sequence}")).expect("an id is text"),
        timestamp_ms: UnixMillis::new(sequence.try_into().expect("a small count")),
        kind: crate::event::EventKind::WorkTransition {
            work_item_id: OperationId::new(work_item_id).expect("an id is text"),
            previous: Some(QueueStatus::Running),
            current,
            reason: reason.map(|text| crate::text::CancellationReason::new(text).expect("a reason is text")),
        },
    }
}

#[test]
fn clone_latest_failure_reason_is_none_without_a_standing_failure() {
    let events = [work_transition(1, "r-work", QueueStatus::Completed, None)];
    assert_eq!(clone_latest_failure_reason(&events), None);
}

#[test]
fn clone_latest_failure_reason_reads_the_standing_failure() {
    let events = [
        work_transition(1, "r-work", QueueStatus::Failed, Some("read failed")),
        work_transition(2, "s-work", QueueStatus::Running, None),
    ];
    assert_eq!(clone_latest_failure_reason(&events), Some("read failed".to_owned()));
}

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a valid session id")
}

fn ledger_content(raw: &str) -> DeliveryContent {
    DeliveryContent::new(raw).expect("delivery content")
}

fn delivery(index: u64, target_id: &str) -> DeliveryInput {
    DeliveryInput {
        id: OperationId::new(format!("delivery-{index:02}")).expect("an operation id"),
        source_id: session("child"),
        target_id: session(target_id),
        work_id: None,
        operation_id: None,
        operation_identity_admitted: false,
        timestamp_ms: UnixMillis::new(i64::try_from(index).expect("a small index")),
        payload: DeliveryPayload::Message(ledger_content(&format!("reported {index}"))),
    }
}

fn pending_approval(id: &str, root_id: &str, at: i64) -> ApprovalInput {
    let operation_id = OperationId::new(id).expect("an operation id");
    let prospective_parent = session("new-parent");
    let subject = crate::communication::RelationshipApproval::new(
        crate::command::RelationshipAction::Attach,
        prospective_parent.clone(),
        operation_id.clone(),
    )
    .expect("attach names a prospective parent");
    ApprovalInput {
        id: operation_id.clone(),
        child_id: session(root_id),
        root_id: session(root_id),
        subject: ApprovalSubject::Relationship(subject),
        prepared_fingerprint: PreparedFingerprint::of_relationship(
            crate::command::RelationshipAction::Attach,
            root_id,
            prospective_parent.as_str(),
            operation_id.as_str(),
        ),
        label: ledger_content("attach approval"),
        explanation: None,
        created_at_ms: UnixMillis::new(at),
    }
}

#[test]
fn acknowledged_sequence_is_zero_without_a_matching_cursor() {
    let ledger = Ledger::new(session("child"));
    assert_eq!(acknowledged_sequence(&ledger, &session("root")), 0);
}

#[test]
fn acknowledged_sequence_reads_this_readers_cursor() {
    let mut ledger = Ledger::new(session("child"));
    ledger
        .append_delivery(delivery(1, "root"))
        .expect("a delivery the ledger accepts");
    ledger
        .append_delivery(delivery(2, "root"))
        .expect("a delivery the ledger accepts");
    ledger
        .acknowledge_target(&consumer_id(), &session("root"), 1)
        .expect("an acknowledgement the ledger accepts");
    assert_eq!(acknowledged_sequence(&ledger, &session("root")), 1);
}

#[test]
fn cursor_stale_is_false_with_nothing_written() {
    let ledger = Ledger::new(session("child"));
    assert!(!cursor_stale(&ledger, &session("root")));
}

#[test]
fn cursor_stale_falls_back_to_the_retention_gap_without_a_cursor() {
    let mut ledger = Ledger::new(session("child"));
    ledger
        .append_delivery(delivery(1, "root"))
        .expect("a delivery the ledger accepts");
    ledger.evict_oldest_delivery().expect("an eviction the ledger accepts");
    assert!(cursor_stale(&ledger, &session("root")));
}

#[test]
fn cursor_stale_reads_this_readers_cursor_once_it_falls_behind_eviction() {
    let mut ledger = Ledger::new(session("child"));
    ledger
        .append_delivery(delivery(1, "root"))
        .expect("a delivery the ledger accepts");
    ledger
        .append_delivery(delivery(2, "root"))
        .expect("a delivery the ledger accepts");
    ledger
        .acknowledge_target(&consumer_id(), &session("root"), 1)
        .expect("an acknowledgement the ledger accepts");
    ledger.evict_oldest_delivery().expect("an eviction the ledger accepts");
    assert!(!cursor_stale(&ledger, &session("root")));
    ledger.evict_oldest_delivery().expect("an eviction the ledger accepts");
    assert!(cursor_stale(&ledger, &session("root")));
}

#[test]
fn project_ledger_reads_unread_activity_and_pending_approvals() {
    let mut ledger = Ledger::new(session("child"));
    for index in 1..=3 {
        ledger
            .append_delivery(delivery(index, "root"))
            .expect("a delivery the ledger accepts");
    }
    ledger
        .append_delivery(delivery(4, "someone-else"))
        .expect("a delivery the ledger accepts");
    ledger
        .acknowledge_target(&consumer_id(), &session("root"), 1)
        .expect("an acknowledgement the ledger accepts");
    ledger
        .register_approval(pending_approval("approval-1", "root", 10))
        .expect("an approval the ledger accepts");
    ledger
        .register_approval(pending_approval("approval-2", "someone-else", 11))
        .expect("an approval the ledger accepts");

    let mut node = init_node(tree_node("child", "parent"), false);
    project_ledger(&mut node, &ledger, &session("root"));

    assert!(!node.stale);
    assert_eq!(node.unread_count, 2);
    assert!(!node.unread_truncated);
    assert_eq!(node.through_sequence, 3);
    assert_eq!(
        node.activity.iter().map(|entry| entry.sequence).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(
        node.approvals
            .iter()
            .map(|approval| approval.id.clone())
            .collect::<Vec<_>>(),
        vec![OperationId::new("approval-1").expect("an operation id")]
    );
}

#[test]
fn project_ledger_bounds_unread_and_activity_to_max_activity() {
    let mut ledger = Ledger::new(session("child"));
    for index in 1..=(MAX_ACTIVITY as u64 + 4) {
        ledger
            .append_delivery(delivery(index, "root"))
            .expect("a delivery the ledger accepts");
    }

    let mut node = init_node(tree_node("child", "parent"), false);
    project_ledger(&mut node, &ledger, &session("root"));

    assert_eq!(node.unread_count, MAX_ACTIVITY);
    assert!(node.unread_truncated);
    assert_eq!(node.activity.len(), MAX_ACTIVITY);
    assert_eq!(node.activity.first().expect("at least one entry").sequence, 5);
    assert_eq!(
        node.activity.last().expect("at least one entry").sequence,
        MAX_ACTIVITY as u64 + 4
    );
}

async fn store_holding(names: &[&str]) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    for name in names {
        sessions.put_dir(name, FileMode::PRIVATE_DIR).put_file(
            MANIFEST_FILE,
            stored_session(name),
            FileMode::PRIVATE_FILE,
        );
    }
    sessions.put_file(
        INDEX_FILE,
        SessionIndex::new(Vec::new()).encode().into_bytes(),
        FileMode::PRIVATE_FILE,
    );
    let root = SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable)
        .await
        .expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn stored_session(id: &str) -> Vec<u8> {
    format!(
            r#"{{"schema_version":2,"id":"{id}","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":0,"total_output_tokens":0}}"#
        )
        .into_bytes()
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("model-from-settings").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

fn child_record(child_id: &str, parent_id: &str) -> Record {
    Record {
        child_id: session(child_id),
        generation: 0,
        parent_id: Some(session(parent_id)),
        mode: Mode::Persistent,
        configuration: Configuration::new(SubagentName::new("configured child").expect("a subagent name")),
        state: State::Idle,
        archived_from: None,
        queue: Vec::new(),
        events: Vec::new(),
        operations: Vec::new(),
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(2),
        worktree: None,
    }
}

async fn store_control(sessions: &SessionStore, record: &Record) {
    let mut capability = sessions
        .open_subagent_control_writable(&record.child_id)
        .await
        .expect("a writable subagent branch");
    control_store::Store::new(&mut capability, record.child_id.clone())
        .save(record)
        .await
        .expect("a saved control record");
}

async fn store_ledger(sessions: &SessionStore, ledger: &Ledger) {
    let mut capability = sessions
        .open_subagent_control_writable(ledger.session_id())
        .await
        .expect("a writable subagent branch");
    communication_store::Store::new(&mut capability, ledger.session_id().clone())
        .save(ledger)
        .await
        .expect("a saved ledger");
}

#[test]
fn project_node_is_degraded_when_the_session_cannot_be_opened() {
    block_on(async {
        let sessions = store_holding(&[]).await;
        let node = project_node::<()>(
            &sessions,
            &session("root-id"),
            None,
            tree_node("missing-child", "root-id"),
        )
        .await;
        assert_eq!(node.degraded, Some(DegradedReason::SessionUnavailable));
        assert_eq!(node.configuration, None);
    });
}

#[test]
fn project_node_reads_configuration_and_ledger_once_both_are_written() {
    block_on(async {
        let sessions = store_holding(&["child-a"]).await;
        let record = child_record("child-a", "root-id");
        store_control(&sessions, &record).await;

        let mut ledger = Ledger::new(session("child-a"));
        ledger
            .append_delivery(delivery(1, "root-id"))
            .expect("a delivery the ledger accepts");
        store_ledger(&sessions, &ledger).await;

        let node = project_node::<()>(&sessions, &session("root-id"), None, tree_node("child-a", "root-id")).await;

        assert_eq!(node.degraded, None);
        assert_eq!(node.configuration, Some(record.configuration));
        assert_eq!(node.unread_count, 1);
        assert_eq!(node.activity.len(), 1);
    });
}

#[test]
fn project_node_defaults_when_no_ledger_has_ever_been_written() {
    block_on(async {
        let sessions = store_holding(&["child-quiet"]).await;
        let record = child_record("child-quiet", "root-id");
        store_control(&sessions, &record).await;

        let node = project_node::<()>(
            &sessions,
            &session("root-id"),
            None,
            tree_node("child-quiet", "root-id"),
        )
        .await;

        assert_eq!(node.degraded, None);
        assert_eq!(node.configuration, Some(record.configuration));
        assert_eq!(node.unread_count, 0);
        assert_eq!(node.activity, Vec::new());
    });
}

#[test]
fn project_node_reads_external_busy_from_the_owner() {
    block_on(async {
        let sessions = store_holding(&[]).await;

        struct Busy;
        impl LiveChildOwner<()> for Busy {
            fn external_busy(&self, _child_id: &SessionId) -> bool {
                true
            }

            fn live_presentation(
                &self,
                _child_id: &SessionId,
            ) -> Option<crate::execution::presentation::LivePresentation<()>> {
                None
            }
        }
        let owner = Busy;

        let node = project_node(
            &sessions,
            &session("root-id"),
            Some(&owner as &dyn LiveChildOwner<()>),
            tree_node("missing-child", "root-id"),
        )
        .await;
        assert!(node.external_busy);
    });
}

#[derive(Debug, Default)]
struct FakePersistence;

#[async_trait::async_trait(?Send)]
impl ApprovalPersistence for FakePersistence {
    async fn register(&self, _approval: PersistedApproval<'_>) -> Result<(), PersistenceError> {
        Ok(())
    }

    async fn commit_response(
        &self,
        _response: &ApprovalResponse,
        _identity_fingerprint: IdentityFingerprint,
    ) -> Result<(), PersistenceError> {
        Ok(())
    }

    async fn invalidate(
        &self,
        _request_id: &OperationId,
        _child_id: &SessionId,
        _invalidation: Invalidation,
        _timestamp_ms: UnixMillis,
    ) -> Result<(), PersistenceError> {
        Ok(())
    }
}

struct SameEntropy;

impl Entropy for SameEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: SameEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: SameEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

/// A store holding real, started sessions, over which a [`Manager`] may
/// build and change relationships.
///
/// [`store_holding`] writes just enough of a session for the projection
/// helpers that only ever read a subagent control branch. Attaching one
/// child to another needs the relationship index a real session start
/// builds, which is more than that shortcut writes.
async fn store_holding_started(harness: &Harness, names: &[&str]) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let root = SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable)
        .await
        .expect("a root under a fresh home");
    let sessions = SessionStore::new(root, workspace(), Arc::new(Settings));
    for name in names {
        let started = trogonai_harness_session::start::start_writable_session(
            &sessions,
            DurableSessionState::new(
                session(name),
                workspace(),
                UnixMillis::new(1),
                started_session_preferences(),
            ),
            &trogonai_harness_session::log::Options::default(),
            trogonai_harness_session::latest_publish::HeldCommitWait {
                within: std::time::Duration::from_millis(2000),
                clock: Arc::clone(&harness.clock),
                timer: Arc::clone(&harness.timer),
                cancel: harness.cancel.clone(),
            },
            &harness.host(),
        )
        .await
        .expect("a fresh session");
        drop(started);
    }
    sessions
}

/// A store holding real, started sessions, some of them carrying one
/// visible turn each so they show up in a resumable discovery page.
async fn store_holding_started_with_visibility(harness: &Harness, entries: &[(&str, bool)]) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let root = SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable)
        .await
        .expect("a root under a fresh home");
    let sessions = SessionStore::new(root, workspace(), Arc::new(Settings));
    for (name, visible) in entries {
        let mut state = DurableSessionState::new(
            session(name),
            workspace(),
            UnixMillis::new(1),
            started_session_preferences(),
        );
        if *visible {
            state.history = trogonai_harness_session::DurableHistory::new(vec![HistoryTurn::Assistant(Box::new(
                AssistantHistoryTurn::new(UserTurn::new("visible prompt"), "visible response"),
            ))]);
        }
        let started = trogonai_harness_session::start::start_writable_session(
            &sessions,
            state,
            &trogonai_harness_session::log::Options::default(),
            trogonai_harness_session::latest_publish::HeldCommitWait {
                within: std::time::Duration::from_millis(2000),
                clock: Arc::clone(&harness.clock),
                timer: Arc::clone(&harness.timer),
                cancel: harness.cancel.clone(),
            },
            &harness.host(),
        )
        .await
        .expect("a fresh session");
        drop(started);
    }
    sessions
}

fn started_session_preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("rust/test1").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

fn manager_context(actor: &str, operation: &str, at: i64) -> crate::manager::Context {
    let mut context = crate::manager::Context::new(session(actor), UnixMillis::new(at));
    context.operation_id = Some(OperationId::new(operation).expect("an operation id"));
    context
}

/// Moves `child_id` through `manager`, the way a caller with authority to
/// move it would.
async fn attach_or_detach(
    harness: &Harness,
    manager: &Manager<'_>,
    actor: &str,
    operation: &str,
    action: crate::command::RelationshipAction,
    child_id: &str,
    parent_id: Option<&str>,
) {
    let command = crate::command::Command::validated(crate::command::CommandInput {
        relationship: Some(crate::command::RelationshipInput {
            action,
            id: child_id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
        }),
        ..crate::command::CommandInput::default()
    })
    .expect("a relationship command");
    let mut moving = manager_context(actor, operation, 1);
    if action != crate::command::RelationshipAction::Detach {
        moving.relationship_authorization = crate::manager::RelationshipAuthorization::Direct;
    }
    let done = manager
        .execute(&harness.host(), &command, &moving)
        .await
        .expect("a child that moved");
    match done {
        crate::manager::Execution::Receipt(receipt) => {
            assert_eq!(receipt.code, crate::operation::OutcomeCode::RelationshipChanged);
        }
        crate::manager::Execution::Inspection(_) => {
            panic!("a move was asked for, not a reading")
        }
    }
}

#[test]
fn load_page_with_tree_limit_returns_a_bounded_page_with_a_next_cursor() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding_started(&harness, &["root", "child-a", "child-b"]).await;
        let manager = Manager::new(&sessions);
        attach_or_detach(
            &harness,
            &manager,
            "root",
            "attach-a",
            crate::command::RelationshipAction::Attach,
            "child-a",
            Some("root"),
        )
        .await;
        attach_or_detach(
            &harness,
            &manager,
            "root",
            "attach-b",
            crate::command::RelationshipAction::Attach,
            "child-b",
            Some("root"),
        )
        .await;

        let loader = Loader::new(&sessions);
        let tree_limit = PageLimit::new(1).expect("a page of one node");
        let snapshot = loader
            .load_page_with_tree_limit::<FakePersistence, ()>(
                &harness.host(),
                &session("root"),
                None,
                None,
                None,
                None,
                tree_limit,
            )
            .await
            .expect("a page of the tree");
        assert_eq!(snapshot.nodes.len(), 1);
        assert_eq!(snapshot.nodes[0].child_id, session("child-a"));
        assert!(snapshot.next_cursor.is_some());
        assert!(!snapshot.restart_required);
    });
}

#[test]
fn load_page_with_tree_limit_restarts_and_returns_a_fresh_page_when_the_cursor_goes_stale() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding_started(&harness, &["root", "child-a", "child-b"]).await;
        let manager = Manager::new(&sessions);
        attach_or_detach(
            &harness,
            &manager,
            "root",
            "attach-a",
            crate::command::RelationshipAction::Attach,
            "child-a",
            Some("root"),
        )
        .await;
        attach_or_detach(
            &harness,
            &manager,
            "root",
            "attach-b",
            crate::command::RelationshipAction::Attach,
            "child-b",
            Some("root"),
        )
        .await;

        let loader = Loader::new(&sessions);
        let tree_limit = PageLimit::new(1).expect("a page of one node");
        let first = loader
            .load_page_with_tree_limit::<FakePersistence, ()>(
                &harness.host(),
                &session("root"),
                None,
                None,
                None,
                None,
                tree_limit,
            )
            .await
            .expect("a page of the tree");
        let stale_cursor = TreeCursor::from_text(first.next_cursor.clone().expect("more nodes than the page held"));

        attach_or_detach(
            &harness,
            &manager,
            "root",
            "detach-a",
            crate::command::RelationshipAction::Detach,
            "child-a",
            None,
        )
        .await;

        let restarted = loader
            .load_page_with_tree_limit::<FakePersistence, ()>(
                &harness.host(),
                &session("root"),
                None,
                None,
                Some(&stale_cursor),
                None,
                tree_limit,
            )
            .await
            .expect("a page of the tree, restarted at the root");
        assert!(restarted.restart_required);
        assert_eq!(restarted.nodes.len(), 1);
        assert_eq!(restarted.nodes[0].child_id, session("child-b"));
    });
}

#[test]
fn load_page_with_tree_limit_includes_pending_approvals_from_the_registry() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding_started(&harness, &["root", "child-a"]).await;

        let (input, registration) = registered_relationship_approval("approval-1", "child-a", "root");
        let mut ledger = Ledger::new(session("child-a"));
        ledger.register_approval(input).expect("an approval the ledger accepts");
        store_ledger(&sessions, &ledger).await;

        let registry = Registry::new(FakePersistence);
        let tracer = Tracer::disabled();
        registry
            .register_relationship(&tracer, registration)
            .await
            .expect("a registration the registry accepts");

        let loader = Loader::new(&sessions);
        let tree_limit = PageLimit::new(MAX_NODES).expect("MAX_NODES is within PageLimit's bound");
        let snapshot = loader
            .load_page_with_tree_limit(
                &harness.host(),
                &session("root"),
                None::<&dyn LiveChildOwner<()>>,
                Some(&registry),
                None,
                None,
                tree_limit,
            )
            .await
            .expect("a page of the tree");
        assert_eq!(snapshot.pending_approval_total, 1);
        assert_eq!(snapshot.pending_approvals.len(), 1);
        assert_eq!(snapshot.pending_approvals[0].child_id, session("child-a"));
    });
}

#[test]
fn load_attach_page_uses_canonical_visible_discovery_and_typed_relationship_state() {
    block_on(async {
        let harness = Harness::new();
        let sessions = store_holding_started_with_visibility(
            &harness,
            &[("root-id", false), ("attached-id", true), ("detached-id", true)],
        )
        .await;
        let manager = Manager::new(&sessions);

        let command = crate::command::Command::validated(crate::command::CommandInput {
            create: Some(crate::command::CreateInput {
                name: Some("attached child".to_owned()),
                mode: Some(Mode::Persistent),
                ..crate::command::CreateInput::default()
            }),
            ..crate::command::CommandInput::default()
        })
        .expect("a create command");
        let mut creating = manager_context("root-id", "create-attached", 2);
        creating.created_child_id = Some(session("attached-id"));
        match manager
            .execute(&harness.host(), &command, &creating)
            .await
            .expect("a child that was created")
        {
            Execution::Receipt(_) => {}
            Execution::Inspection(_) => panic!("a create was asked for, not a reading"),
        }

        let loader = Loader::new(&sessions);
        let page = loader
            .load_attach_page::<()>(&harness.host(), &session("root-id"), None, None)
            .await
            .expect("an attach page");
        let attached = page
            .candidates
            .iter()
            .find(|candidate| candidate.session_id == session("attached-id"))
            .expect("the attached candidate");
        let detached = page
            .candidates
            .iter()
            .find(|candidate| candidate.session_id == session("detached-id"))
            .expect("the detached candidate");

        assert!(attached.control_present);
        assert_eq!(attached.parent_id, Some(session("root-id")));
        assert_eq!(
            attached.relationship_action(&session("root-id")),
            crate::command::RelationshipAction::Detach
        );
        assert!(!detached.control_present);
        assert_eq!(detached.parent_id, None);
        assert_eq!(
            detached.relationship_action(&session("root-id")),
            crate::command::RelationshipAction::Attach
        );
    });
}

#[test]
fn snapshot_content_hash_is_stable_and_sensitive_to_a_nodes_state() {
    let root_id = session("root");
    let mut node = init_node(tree_node("child-a", "root"), false);
    let base = snapshot_content_hash(
        &root_id,
        1,
        std::slice::from_ref(&node),
        &[],
        0,
        0,
        0,
        None,
        false,
        &[],
        false,
    );
    node.state = State::Running;
    let changed = snapshot_content_hash(
        &root_id,
        1,
        std::slice::from_ref(&node),
        &[],
        0,
        0,
        0,
        None,
        false,
        &[],
        false,
    );
    assert_ne!(base, changed);

    let repeat = snapshot_content_hash(
        &root_id,
        1,
        std::slice::from_ref(&node),
        &[],
        0,
        0,
        0,
        None,
        false,
        &[],
        false,
    );
    assert_eq!(changed, repeat);
}

fn registered_relationship_approval(
    request_id: &str,
    child_id: &str,
    root_id: &str,
) -> (ApprovalInput, RelationshipRegistration) {
    let operation_id = OperationId::new(request_id).expect("an operation id");
    let prospective_parent = session("new-parent");
    let relationship = crate::communication::RelationshipApproval::new(
        crate::command::RelationshipAction::Attach,
        prospective_parent.clone(),
        operation_id.clone(),
    )
    .expect("attach names a prospective parent");
    let input = ApprovalInput {
        id: operation_id.clone(),
        child_id: session(child_id),
        root_id: session(root_id),
        subject: ApprovalSubject::Relationship(relationship.clone()),
        prepared_fingerprint: PreparedFingerprint::of_relationship(
            crate::command::RelationshipAction::Attach,
            child_id,
            prospective_parent.as_str(),
            operation_id.as_str(),
        ),
        label: ledger_content("attach approval"),
        explanation: None,
        created_at_ms: UnixMillis::new(10),
    };
    let registration = RelationshipRegistration {
        stable_request_id: operation_id,
        child_id: session(child_id),
        root_id: session(root_id),
        relationship,
        label: ledger_content("attach approval"),
        operation_identity_admitted: false,
        timestamp_ms: UnixMillis::new(10),
    };
    (input, registration)
}

#[test]
fn project_pending_approvals_is_empty_without_a_registry() {
    let sessions = block_on(store_holding(&[]));
    let projection = block_on(project_pending_approvals::<FakePersistence>(
        &sessions,
        None,
        &session("root"),
        0,
    ));
    assert_eq!(projection.revision, 0);
    assert_eq!(projection.total, 0);
    assert!(projection.approvals.is_empty());
}

#[test]
fn project_pending_approval_is_none_when_the_session_cannot_be_opened() {
    let sessions = block_on(store_holding(&[]));
    let route = PendingRoute {
        request_id: OperationId::new("approval-1").expect("an operation id"),
        child_id: session("missing-child"),
        tool_arguments_preview: None,
    };
    assert!(block_on(project_pending_approval(&sessions, &session("root"), &route)).is_none());
}

#[test]
fn project_pending_approval_is_none_when_the_root_id_does_not_match() {
    let sessions = block_on(store_holding(&["child"]));
    let (input, _registration) = registered_relationship_approval("approval-1", "child", "root");
    let mut ledger = Ledger::new(session("child"));
    ledger.register_approval(input).expect("an approval the ledger accepts");
    block_on(store_ledger(&sessions, &ledger));

    let route = PendingRoute {
        request_id: OperationId::new("approval-1").expect("an operation id"),
        child_id: session("child"),
        tool_arguments_preview: None,
    };
    assert!(block_on(project_pending_approval(&sessions, &session("someone-else"), &route)).is_none());
}

#[test]
fn project_pending_approvals_reads_matching_pending_approvals() {
    let sessions = block_on(store_holding(&["child"]));
    let root_id = session("root");
    let (input, registration) = registered_relationship_approval("approval-1", "child", "root");
    let mut ledger = Ledger::new(session("child"));
    ledger.register_approval(input).expect("an approval the ledger accepts");
    block_on(store_ledger(&sessions, &ledger));
    block_on(store_control(&sessions, &child_record("child", "root")));

    let registry = Registry::new(FakePersistence);
    let tracer = Tracer::disabled();
    block_on(registry.register_relationship(&tracer, registration)).expect("a registration the registry accepts");

    let projection = block_on(project_pending_approvals(&sessions, Some(&registry), &root_id, 0));
    assert_eq!(projection.total, 1);
    let approval = projection
        .approvals
        .first()
        .expect("the matching approval was projected");
    assert_eq!(approval.child_id, session("child"));
    assert_eq!(approval.child_name, "configured child");
    assert_eq!(
        approval.request.id,
        OperationId::new("approval-1").expect("an operation id")
    );
}

#[test]
fn acknowledge_does_nothing_when_through_sequence_is_zero() {
    let sessions = block_on(store_holding(&[]));
    let harness = Harness::new();
    let result = block_on(acknowledge(
        &sessions,
        &harness.host(),
        &session("root"),
        &session("child"),
        0,
    ));
    assert!(result.is_ok());
}

#[test]
fn acknowledge_writes_the_readers_cursor_through_the_manager() {
    let sessions = block_on(store_holding(&["child", "root"]));
    block_on(store_control(&sessions, &child_record("child", "root")));
    let mut ledger = Ledger::new(session("child"));
    ledger
        .append_delivery(delivery(1, "root"))
        .expect("a delivery the ledger accepts");
    ledger
        .append_delivery(delivery(2, "root"))
        .expect("a delivery the ledger accepts");
    block_on(store_ledger(&sessions, &ledger));

    let harness = Harness::new();
    block_on(acknowledge(
        &sessions,
        &harness.host(),
        &session("root"),
        &session("child"),
        1,
    ))
    .expect("an acknowledgement the manager accepts");

    let reloaded = block_on(async {
        let mut capability = sessions
            .open_subagent_control_read_only(&session("child"))
            .await
            .expect("a readable subagent branch");
        communication_store::Store::new(&mut capability, session("child"))
            .load()
            .await
            .expect("a loaded ledger")
    });
    assert_eq!(acknowledged_sequence(&reloaded, &session("root")), 1);
}
