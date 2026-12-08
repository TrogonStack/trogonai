mod hardness_acceptance_tests;
use std::num::NonZeroU64;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_permissions::PromptAnswer;
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{DurableSessionPreferences, INDEX_FILE, SessionIndex, SessionSummary, WorkspaceRoot};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::{ModelId, Profile};

use crate::communication::{
    AdmissionGrants, ApprovalInput, DeliveryContent, PreparedFingerprint, RelationshipApproval,
};
use crate::configuration::Configuration;
use crate::control_store::Record;
use crate::lifecycle::Mode;
use crate::name::SubagentName;
use crate::notification::{NotificationPolicy, NotificationPolicyInput};
use crate::work_events::TransitionInput;

use super::*;

/// What a session an older runtime wrote and nobody has touched since looks like.
fn snapshot(id: &str) -> Vec<u8> {
    format!(
            r#"{{"schema_version":2,"id":"{id}","workspace_root":"/projects/trogonai","created_at_ms":100,"updated_at_ms":900,"conversation_language":"en","history":[],"history_len":0,"total_input_tokens":0,"total_output_tokens":0}}"#
        )
        .into_bytes()
}

struct SameEntropy;

impl Entropy for SameEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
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

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("the test names a valid session")
}

fn operation(raw: &str) -> OperationId {
    OperationId::new(raw).expect("the test names a valid operation")
}

fn content(raw: &str) -> DeliveryContent {
    DeliveryContent::new(raw).expect("the test writes admissible content")
}

fn fingerprint(byte: u8) -> PreparedFingerprint {
    PreparedFingerprint::from_hash(ContentHash::from_bytes([byte; 32]))
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

/// A store over a fresh home holding a session per name in `names`.
fn store_holding(names: &[&str]) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let mut rows = Vec::new();
    for name in names {
        sessions
            .put_dir(name, FileMode::PRIVATE_DIR)
            .put_file(MANIFEST_FILE, snapshot(name), FileMode::PRIVATE_FILE);
        let mut row = SessionSummary::new(session(name), UnixMillis::new(100), UnixMillis::new(100), 1);
        row.workspace_root = Some(workspace());
        rows.push(row);
    }
    sessions.put_file(
        INDEX_FILE,
        SessionIndex::new(rows).encode().into_bytes(),
        FileMode::PRIVATE_FILE,
    );
    let root = block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("a root under a fresh home");
    SessionStore::new(root, workspace(), Arc::new(Settings))
}

fn child_record(child_id: &str, parent_id: Option<&str>) -> Record {
    Record {
        child_id: session(child_id),
        generation: 0,
        parent_id: parent_id.map(session),
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new("research").expect("a subagent name"),
            model: None,
            effort: None,
            permission_mode: PermissionMode::Yolo,
            notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                .expect("a notification policy"),
            access: crate::configuration::ChildAccess::Full,
            isolation: crate::configuration::ChildIsolation::Shared,
        },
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

/// A record for a child whose one turn has got as far as `status`.
///
/// The history is appended rather than assumed: a record whose queue says
/// something its events never said is not one the runtime could have left behind, and
/// the store refuses to file it.
fn with_work(child_id: &str, parent_id: &str, work_id: &str, status: QueueStatus) -> Record {
    let mut record = child_record(child_id, Some(parent_id));
    let mut work = QueuedMessage::new(
        operation(work_id),
        session(parent_id),
        "run the tests",
        UnixMillis::new(1),
    );
    work.status = status;
    record.queue.push(work);
    record.state = match status {
        QueueStatus::Running => State::Running,
        QueueStatus::AwaitingApproval => State::AwaitingApproval,
        _ => State::Idle,
    };
    let transition = |previous: Option<QueueStatus>, current: QueueStatus| TransitionInput {
        work_item_id: operation(work_id),
        previous,
        current,
        reason: None,
    };
    let mut transitions = vec![
        transition(None, QueueStatus::Pending),
        transition(Some(QueueStatus::Pending), QueueStatus::Running),
    ];
    if status != QueueStatus::Running {
        transitions.push(transition(Some(QueueStatus::Running), status));
    }
    work_events::append_revision(&mut record, &transitions, UnixMillis::new(2))
        .expect("a record with room for its own history");
    record
}

/// A record for a child that is running one turn, blocked on an approval.
fn blocked_on(child_id: &str, parent_id: &str, work_id: &str) -> Record {
    with_work(child_id, parent_id, work_id, QueueStatus::AwaitingApproval)
}

fn write_record(sessions: &SessionStore, record: &Record) {
    let id = record.child_id.clone();
    let mut capability = block_on(sessions.open_subagent_control_writable(&id)).expect("a session the test wrote");
    block_on(control_store::Store::new(&mut capability, id).save(record)).expect("a record the test may write");
}

fn read_record(sessions: &SessionStore, child_id: &str) -> Record {
    let id = session(child_id);
    let mut capability = block_on(sessions.open_subagent_control_read_only(&id)).expect("a session the test wrote");
    block_on(control_store::Store::new(&mut capability, id).load()).expect("a record the test wrote")
}

fn read_ledger(sessions: &SessionStore, child_id: &str) -> Ledger {
    let id = session(child_id);
    let mut capability = block_on(sessions.open_subagent_control_read_only(&id)).expect("a session the test wrote");
    block_on(communication_store::Store::new(&mut capability, id).load())
        .expect("a communication record the test wrote")
}

fn tool_approval(id: &str, child_id: &str, root_id: &str, work_id: &str) -> ApprovalInput {
    ApprovalInput {
        id: operation(id),
        child_id: session(child_id),
        root_id: session(root_id),
        subject: ApprovalSubject::Tool {
            work_id: operation(work_id),
            command: None,
            repository_git_programs: None,
            file: None,
            grants: AdmissionGrants::default(),
        },
        prepared_fingerprint: fingerprint(3),
        label: content("run the tests"),
        explanation: None,
        created_at_ms: UnixMillis::new(5),
    }
}

fn relationship_approval(id: &str, child_id: &str, root_id: &str, prospective_parent_id: &str) -> ApprovalInput {
    ApprovalInput {
        id: operation(id),
        child_id: session(child_id),
        root_id: session(root_id),
        subject: ApprovalSubject::Relationship(
            RelationshipApproval::new(
                RelationshipAction::Attach,
                session(prospective_parent_id),
                operation("attach-operation"),
            )
            .expect("an action that names a parent"),
        ),
        prepared_fingerprint: fingerprint(4),
        label: content("attach this child"),
        explanation: None,
        created_at_ms: UnixMillis::new(5),
    }
}

fn offered(input: &ApprovalInput) -> PersistedApproval<'_> {
    PersistedApproval {
        input,
        operation_identity_admitted: true,
    }
}

fn answer(request_id: &str, child_id: &str, decision: PromptAnswer) -> ApprovalResponse {
    ApprovalResponse {
        request_id: operation(request_id),
        child_id: session(child_id),
        decision,
        timestamp_ms: UnixMillis::new(9),
    }
}

#[test]
fn every_refusal_spells_itself_the_way_the_contract_does() {
    assert_eq!(DurableError::ChildNotAttached.name(), "ChildNotAttached");
    assert_eq!(DurableError::RelationshipCycle.name(), "RelationshipCycle");
    assert_eq!(DurableError::GraphTooDeep.name(), "GraphTooDeep");
    assert_eq!(DurableError::InvalidRequest.name(), "InvalidRequest");
    assert_eq!(DurableError::RequestConflict.name(), "RequestConflict");
    assert_eq!(DurableError::RequestResolved.name(), "RequestResolved");
    assert_eq!(DurableError::LockBusy.name(), "LockBusy");
    assert_eq!(DurableError::LockUnsupported.name(), "LockUnsupported");
    assert_eq!(DurableError::StoreUnavailable.name(), "StoreUnavailable");
    assert_eq!(DurableError::CommitIndeterminate.name(), "CommitIndeterminate");
    assert_eq!(DurableError::CapacityExceeded.name(), "CapacityExceeded");
}

#[test]
fn the_registry_is_told_a_full_record_apart_from_every_other_refusal() {
    assert_eq!(
        PersistenceError::from(DurableError::CapacityExceeded),
        PersistenceError::CapacityExceeded
    );
    for refusal in [
        DurableError::ChildNotAttached,
        DurableError::RelationshipCycle,
        DurableError::GraphTooDeep,
        DurableError::InvalidRequest,
        DurableError::RequestConflict,
        DurableError::RequestResolved,
        DurableError::LockBusy,
        DurableError::LockUnsupported,
        DurableError::StoreUnavailable,
        DurableError::CommitIndeterminate,
    ] {
        assert_eq!(
            PersistenceError::from(refusal),
            PersistenceError::CommitFailed,
            "the registry only needs to know that {} did not land",
            refusal.name()
        );
    }
}

#[test]
fn a_generation_that_cannot_be_advanced_reads_as_a_record_that_will_not_hold_it() {
    assert_eq!(
        DurableError::from(MutationError::GenerationExhausted),
        DurableError::InvalidRequest
    );
    assert_eq!(
        DurableError::from(MutationError::ApprovalConflict),
        DurableError::RequestConflict
    );
    assert_eq!(
        DurableError::from(MutationError::CapacityExceeded),
        DurableError::CapacityExceeded
    );
}

#[test]
fn only_a_turn_that_could_still_reach_the_call_is_active_work() {
    let mut running = QueuedMessage::new(operation("w1"), session("p1"), "run the tests", UnixMillis::new(1));
    running.status = QueueStatus::Running;
    let mut waiting = running.clone();
    waiting.id = operation("w2");
    waiting.status = QueueStatus::AwaitingApproval;
    let mut cancelled = running.clone();
    cancelled.id = operation("w3");
    cancelled.status = QueueStatus::Cancelled;
    let queue = vec![running, waiting, cancelled];

    assert!(work_is_active(&queue, &operation("w1")));
    assert!(work_is_active(&queue, &operation("w2")));
    assert!(!work_is_active(&queue, &operation("w3")));
    assert!(
        !work_is_active(&queue, &operation("w4")),
        "a turn the queue has never heard of has ended"
    );
}

#[test]
fn an_answer_is_a_replay_only_of_the_approval_it_names_and_the_status_it_left() {
    let mut ledger = Ledger::new(session("c1"));
    ledger
        .register_approval(tool_approval("a1", "c1", "p1", "w1"))
        .expect("an approval the record holds");
    ledger
        .find_approval(&operation("a1"))
        .expect("the approval just written")
        .resolve(
            Invalidation::Cancelled.status(),
            UnixMillis::new(6),
            NonZeroU64::new(1).expect("a real revision"),
        );
    let stored = ledger
        .find_approval(&operation("a1"))
        .expect("the approval just written")
        .clone();

    assert!(!approval_response_matches(
        &stored,
        &answer("a1", "c1", PromptAnswer::Deny)
    ));
    assert!(
        !approval_response_matches(&stored, &answer("a2", "c1", PromptAnswer::Deny)),
        "an answer to another approval is not a replay of this one"
    );
    assert!(
        !approval_response_matches(&stored, &answer("a1", "c2", PromptAnswer::Deny)),
        "an answer naming another child is not a replay of this one"
    );
}

#[test]
fn an_answer_already_written_down_reads_as_the_same_answer_again() {
    let mut ledger = Ledger::new(session("c1"));
    ledger
        .register_approval(tool_approval("a1", "c1", "p1", "w1"))
        .expect("an approval the record holds");
    let approval = ledger
        .find_approval(&operation("a1"))
        .expect("the approval just written");
    approval
        .apply(
            ApprovalDecision::Deny,
            UnixMillis::new(6),
            NonZeroU64::new(1).expect("a real revision"),
        )
        .expect("an answer nobody gave yet");
    let stored = approval.clone();

    assert!(approval_response_matches(
        &stored,
        &answer("a1", "c1", PromptAnswer::Deny)
    ));
    assert!(
        !approval_response_matches(&stored, &answer("a1", "c1", PromptAnswer::Once)),
        "a different answer to the same approval is not a replay"
    );
}

#[test]
fn an_ancestry_walk_ends_at_the_session_that_has_no_parent() {
    let sessions = store_holding(&["c1", "p1", "root"]);
    write_record(&sessions, &child_record("c1", Some("p1")));
    write_record(&sessions, &child_record("p1", Some("root")));

    let chain = block_on(discover_chain(&sessions, &session("c1"))).expect("an ancestry that reaches a root");

    assert_eq!(chain, vec![session("c1"), session("p1"), session("root")]);
}

#[test]
fn an_ancestry_walk_from_a_child_with_no_record_is_refused() {
    let sessions = store_holding(&["c1"]);

    assert_eq!(
        block_on(discover_chain(&sessions, &session("c1"))),
        Err(DurableError::ChildNotAttached)
    );
}

#[test]
fn an_ancestry_walk_that_may_start_outside_the_tree_tolerates_a_session_with_no_record() {
    let sessions = store_holding(&["p1"]);

    let chain = block_on(discover_chain_from(&sessions, &session("p1"), FirstRecord::Optional))
        .expect("a session that is not a child yet");

    assert_eq!(chain, vec![session("p1")]);
}

#[test]
fn an_ancestry_that_comes_back_to_where_it_started_is_refused() {
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &child_record("c1", Some("p1")));
    write_record(&sessions, &child_record("p1", Some("c1")));

    assert_eq!(
        block_on(discover_chain(&sessions, &session("c1"))),
        Err(DurableError::RelationshipCycle)
    );
}

#[test]
fn a_registered_approval_is_written_down_with_the_delivery_that_announces_it() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");

    block_on(registry.register(offered(&input))).expect("an approval the records hold");

    let ledger = read_ledger(&sessions, "c1");
    let approvals = ledger.approvals();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].id, operation("a1"));
    assert_eq!(approvals[0].status(), ApprovalStatus::Pending);
    assert_eq!(approvals[0].identity_fingerprint, input.identity_fingerprint());
    let deliveries = ledger.deliveries();
    assert_eq!(deliveries.len(), 1, "the root is told there is one waiting");
    assert_eq!(deliveries[0].target_id, session("p1"));
    assert_eq!(deliveries[0].operation_id, Some(operation("a1")));
}

#[test]
fn an_approval_for_a_turn_the_queue_is_no_longer_running_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &with_work("c1", "p1", "w1", QueueStatus::Completed));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");

    assert_eq!(
        block_on(registry.register(offered(&input))),
        Err(DurableError::InvalidRequest)
    );
}

#[test]
fn an_approval_naming_a_root_the_child_does_not_hang_from_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1", "elsewhere"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "elsewhere", "w1");

    assert_eq!(
        block_on(registry.register(offered(&input))),
        Err(DurableError::ChildNotAttached)
    );
}

#[test]
fn an_approval_from_a_child_that_is_already_finished_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    let mut record = child_record("c1", Some("p1"));
    record.state = State::Archived;
    record.archived_from = Some(State::Idle);
    write_record(&sessions, &record);
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = relationship_approval("r1", "c1", "p1", "p1");

    assert_eq!(
        block_on(registry.register(offered(&input))),
        Err(DurableError::InvalidRequest)
    );
}

#[test]
fn a_relationship_approval_reads_back_as_the_change_it_proposed() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = relationship_approval("r1", "c1", "p1", "p1");

    block_on(registry.register(offered(&input))).expect("an approval the records hold");

    let continuation = block_on(registry.load_relationship_continuation(&session("c1"), &operation("r1")))
        .expect("a proposal the record still knows");
    assert_eq!(
        continuation,
        RelationshipContinuation {
            child_id: session("c1"),
            root_id: session("p1"),
            action: RelationshipAction::Attach,
            prospective_parent_id: session("p1"),
            operation_id: operation("attach-operation"),
            status: ApprovalStatus::Pending,
        }
    );
}

#[test]
fn a_tool_approval_has_no_relationship_to_continue() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");
    block_on(registry.register(offered(&input))).expect("an approval the records hold");

    assert_eq!(
        block_on(registry.load_relationship_continuation(&session("c1"), &operation("a1"))),
        Err(DurableError::InvalidRequest)
    );
}

#[test]
fn an_answer_is_written_down_and_the_turn_it_blocked_is_let_go() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");
    block_on(registry.register(offered(&input))).expect("an approval the records hold");

    block_on(registry.commit_response(&answer("a1", "c1", PromptAnswer::Once), input.identity_fingerprint()))
        .expect("an answer the records take");

    let ledger = read_ledger(&sessions, "c1");
    assert_eq!(
        ledger.approvals()[0].status(),
        ApprovalStatus::AllowedOnce,
        "the record is what says the approval was answered"
    );
    let record = read_record(&sessions, "c1");
    assert_eq!(
        record.queue[0].status,
        QueueStatus::Running,
        "the turn the approval was blocking runs again"
    );
    assert_eq!(record.state, State::Running);
}

#[test]
fn an_answer_to_an_approval_that_is_not_the_one_offered_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");
    block_on(registry.register(offered(&input))).expect("an approval the records hold");
    let other = tool_approval("a1", "c1", "p1", "w2");

    assert_eq!(
        block_on(registry.commit_response(&answer("a1", "c1", PromptAnswer::Once), other.identity_fingerprint(),)),
        Err(DurableError::RequestConflict)
    );
    assert_eq!(
        read_ledger(&sessions, "c1").approvals()[0].status(),
        ApprovalStatus::Pending
    );
}

#[test]
fn an_approval_nobody_is_going_to_answer_is_retired() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");
    block_on(registry.register(offered(&input))).expect("an approval the records hold");

    block_on(registry.invalidate(
        &operation("a1"),
        &session("c1"),
        Invalidation::Cancelled,
        UnixMillis::new(9),
    ))
    .expect("a retirement the record takes");

    assert_eq!(
        read_ledger(&sessions, "c1").approvals()[0].status(),
        ApprovalStatus::Cancelled
    );
}

#[test]
fn retiring_an_approval_that_is_already_at_that_status_changes_nothing() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");
    block_on(registry.register(offered(&input))).expect("an approval the records hold");
    block_on(registry.invalidate(
        &operation("a1"),
        &session("c1"),
        Invalidation::Cancelled,
        UnixMillis::new(9),
    ))
    .expect("a retirement the record takes");
    let settled = read_ledger(&sessions, "c1").generation();

    block_on(registry.invalidate(
        &operation("a1"),
        &session("c1"),
        Invalidation::Cancelled,
        UnixMillis::new(11),
    ))
    .expect("the same retirement again");

    assert_eq!(
        read_ledger(&sessions, "c1").generation(),
        settled,
        "retiring what is already retired does not revise the record"
    );
}

#[test]
fn retiring_an_approval_somebody_already_answered_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");
    block_on(registry.register(offered(&input))).expect("an approval the records hold");
    block_on(registry.commit_response(&answer("a1", "c1", PromptAnswer::Once), input.identity_fingerprint()))
        .expect("an answer the records take");

    assert_eq!(
        block_on(registry.invalidate(
            &operation("a1"),
            &session("c1"),
            Invalidation::Cancelled,
            UnixMillis::new(11),
        )),
        Err(DurableError::RequestResolved)
    );
}

#[test]
fn a_stale_retirement_still_closes_a_relationship_that_was_allowed_once() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = relationship_approval("r1", "c1", "p1", "p1");
    block_on(registry.register(offered(&input))).expect("an approval the records hold");
    block_on(registry.commit_response(&answer("r1", "c1", PromptAnswer::Once), input.identity_fingerprint()))
        .expect("an answer the records take");

    block_on(registry.invalidate(
        &operation("r1"),
        &session("c1"),
        Invalidation::Stale,
        UnixMillis::new(11),
    ))
    .expect("a relationship whose change has since been carried out");

    assert_eq!(
        read_ledger(&sessions, "c1").approvals()[0].status(),
        ApprovalStatus::Stale
    );
}

#[test]
fn retiring_an_approval_that_belongs_to_another_child_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let registry = DurableRegistry::new(&sessions, &host);
    let input = tool_approval("a1", "c1", "p1", "w1");
    block_on(registry.register(offered(&input))).expect("an approval the records hold");

    assert_eq!(
        block_on(registry.invalidate(
            &operation("a2"),
            &session("c1"),
            Invalidation::Cancelled,
            UnixMillis::new(11),
        )),
        Err(DurableError::InvalidRequest)
    );
}
