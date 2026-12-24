use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::log_markers::{MANIFEST_FILE, OpenMode};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{DurableSessionPreferences, INDEX_FILE, SessionIndex, SessionSummary, WorkspaceRoot};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile};

use crate::communication::DeliveryContent;
use crate::configuration::Configuration;
use crate::lifecycle::Mode;
use crate::name::SubagentName;
use crate::notification::{NotificationPolicyInput, StopCondition, TerminalEvents};

use super::*;

struct Injected<'a> {
    native: NativeSchedulerPersistence<'a>,
    locks: std::rc::Rc<std::cell::Cell<usize>>,
}
impl<'a> Injected<'a> {
    fn new(sessions: &'a SessionStore) -> Self {
        Self {
            native: NativeSchedulerPersistence::new(sessions),
            locks: Default::default(),
        }
    }
}
#[async_trait::async_trait(?Send)]
impl SchedulerPersistence for Injected<'_> {
    async fn read_control(&self, id: &SessionId) -> Result<Option<Record>, Error> {
        self.native.read_control(id).await
    }
    async fn read_ledger(&self, id: &SessionId) -> Result<Ledger, crate::scheduler_persistence::RoutingReadError> {
        self.native.read_ledger(id).await
    }
    async fn lock<'a>(
        &'a self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + 'a>, Error> {
        self.locks.set(self.locks.get() + 1);
        self.native.lock(host, id).await
    }
}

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
    SessionId::new(raw).expect("a session id")
}

fn operation(raw: &str) -> OperationId {
    OperationId::new(raw).expect("an operation id")
}

fn consumer(raw: &str) -> ConsumerId {
    ConsumerId::new(raw).expect("a consumer id")
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/projects/trogonai").expect("an absolute root")
}

fn limit(of: usize) -> PageLimit {
    PageLimit::new(of).expect("a page limit")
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

fn save_control(sessions: &SessionStore, record: &Record) {
    block_on(store_control(sessions, record));
}

fn queued(id: &str, source_id: &str, status: QueueStatus) -> QueuedMessage {
    let mut message = QueuedMessage::new(
        operation(id),
        session(source_id),
        "do the thing",
        UnixMillis::new(1_000),
    );
    message.status = status;
    message
}

/// A child record whose queue holds one work item in `status`, with the
/// transition history the control store demands of a record it will accept.
fn work_record(work_id: &str, status: QueueStatus, timestamp_ms: i64) -> Record {
    let chain = match status {
        QueueStatus::Pending => vec![QueueStatus::Pending],
        QueueStatus::Running => vec![QueueStatus::Pending, QueueStatus::Running],
        other => vec![QueueStatus::Pending, QueueStatus::Running, other],
    };
    let mut record = child_record("child", Some("parent"));
    let mut previous = None;
    for (index, current) in chain.iter().enumerate() {
        let sequence = u64::try_from(index + 1).expect("an event sequence");
        record.events.push(Event {
            sequence,
            revision: 1,
            id: operation(work_id),
            timestamp_ms: UnixMillis::new(timestamp_ms),
            kind: EventKind::WorkTransition {
                work_item_id: operation(work_id),
                previous,
                current: *current,
                reason: None,
            },
        });
        previous = Some(*current);
    }
    record.generation = 1;
    record.next_event_sequence = u64::try_from(record.events.len() + 1).expect("an event sequence");
    record.queue = vec![queued(work_id, "parent", status)];
    record.state = match status {
        QueueStatus::Pending => State::Queued,
        QueueStatus::Running => State::Running,
        QueueStatus::AwaitingApproval => State::AwaitingApproval,
        _ => State::Idle,
    };
    record
}

fn running_record(work_id: &str) -> Record {
    work_record(work_id, QueueStatus::Running, 1_000)
}

fn transition(work_id: &str, status: QueueStatus, timestamp_ms: i64) -> Event {
    Event {
        sequence: 1,
        revision: 1,
        id: operation("r-event"),
        timestamp_ms: UnixMillis::new(timestamp_ms),
        kind: EventKind::WorkTransition {
            work_item_id: operation(work_id),
            previous: Some(QueueStatus::Running),
            current: status,
            reason: None,
        },
    }
}

fn reporting_policy(interval_ms: Option<u64>) -> NotificationPolicy {
    NotificationPolicy::validated(NotificationPolicyInput {
        terminal: TerminalEvents::default(),
        milestones: Vec::new(),
        report_interval_ms: interval_ms,
        report_duration_ms: None,
        stop_conditions: vec![StopCondition::Terminal],
    })
    .expect("a notification policy")
}

fn message(id: &str, source_id: &str, target_id: &str, text: &str) -> DeliveryInput {
    DeliveryInput {
        id: operation(id),
        source_id: session(source_id),
        target_id: session(target_id),
        work_id: None,
        operation_id: None,
        operation_identity_admitted: false,
        timestamp_ms: UnixMillis::new(1_000),
        payload: DeliveryPayload::Message(DeliveryContent::new(text).expect("what a child said")),
    }
}

/// A child under one parent, both stored, with the child's control record
/// naming the parent.
fn family() -> SessionStore {
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &child_record("child", Some("parent")));
    sessions
}

fn route<'route>(
    owner: &'route SessionId,
    reader: &'route ConsumerId,
    target: &'route SessionId,
) -> DeliveryRoute<'route> {
    DeliveryRoute {
        owner_session_id: owner,
        consumer_id: reader,
        target_session_id: target,
    }
}

#[test]
fn injected_transactions_release_the_canonical_lock_on_drop_and_rejection() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    block_on(async {
        let transaction = injected.lock(&harness.host(), &session("child")).await.unwrap();
        drop(transaction);
        manager
            .publish(
                &harness.host(),
                &session("child"),
                message("d1", "child", "parent", "one"),
            )
            .await
            .unwrap();
        assert_eq!(
            manager
                .page(
                    &harness.host(),
                    route(&session("child"), &consumer("reader"), &session("stranger")),
                    None,
                    limit(8)
                )
                .await,
            Err(Error::InvalidRequest)
        );
        let native = Manager::new(&sessions);
        let page = native
            .page(
                &harness.host(),
                route(&session("child"), &consumer("reader"), &session("parent")),
                None,
                limit(8),
            )
            .await
            .unwrap();
        assert_eq!(page.deliveries.len(), 1);
        assert_eq!(
            manager
                .publish(
                    &harness.host(),
                    &session("missing"),
                    message("d2", "child", "parent", "two")
                )
                .await,
            Err(Error::SessionNotFound)
        );
        assert!(injected.locks.get() >= 3);
    });
}

#[test]
fn what_a_child_published_comes_back_on_the_page_its_parent_reads() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let parent = session("parent");
    let reader = consumer("parent-turn");

    block_on(async {
        manager
            .publish(
                &harness.host(),
                &child,
                message("d1", "child", "parent", "the first thing"),
            )
            .await
            .expect("a published delivery");
        let page = manager
            .page(&harness.host(), route(&child, &reader, &parent), None, limit(8))
            .await
            .expect("a page");

        assert_eq!(page.deliveries.len(), 1);
        assert_eq!(page.through_sequence, 1);
        assert!(!page.has_more);
    });
}

#[test]
fn publishing_the_same_delivery_twice_writes_it_once() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");

    block_on(async {
        let first = manager
            .publish(
                &harness.host(),
                &child,
                message("d1", "child", "parent", "the first thing"),
            )
            .await
            .expect("a published delivery");
        let second = manager
            .publish(
                &harness.host(),
                &child,
                message("d1", "child", "parent", "the first thing"),
            )
            .await
            .expect("the same delivery again");

        assert_eq!(first, AppendResult::Appended(1));
        assert_eq!(second, AppendResult::Duplicate(1));
    });
}

#[test]
fn an_acknowledged_page_is_not_read_again() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let parent = session("parent");
    let reader = consumer("parent-turn");

    block_on(async {
        manager
            .publish(
                &harness.host(),
                &child,
                message("d1", "child", "parent", "the first thing"),
            )
            .await
            .expect("a published delivery");
        manager
            .acknowledge(&harness.host(), route(&child, &reader, &parent), 1)
            .await
            .expect("an acknowledged page");
        let page = manager
            .page(&harness.host(), route(&child, &reader, &parent), None, limit(8))
            .await
            .expect("a page");

        assert!(page.deliveries.is_empty());
    });
}

#[test]
fn a_child_that_has_never_said_anything_pages_as_empty() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let parent = session("parent");
    let reader = consumer("parent-turn");

    let page = block_on(manager.page(&harness.host(), route(&child, &reader, &parent), None, limit(8)))
        .expect("a page over no record");

    assert_eq!(page.generation, 0);
    assert!(page.deliveries.is_empty());
    assert_eq!(page.through_sequence, 0);
}

#[test]
fn a_target_the_reader_does_not_descend_from_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child", "stranger"]);
    save_control(&sessions, &child_record("child", Some("parent")));
    save_control(&sessions, &child_record("parent", None));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let stranger = session("stranger");
    let reader = consumer("parent-turn");

    let refused = block_on(manager.page(&harness.host(), route(&child, &reader, &stranger), None, limit(8)));

    assert_eq!(refused, Err(Error::InvalidRequest));
}

#[test]
fn a_chain_of_parents_that_comes_back_around_is_a_record_trogonai_did_not_write() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child", "stranger"]);
    save_control(&sessions, &child_record("child", Some("parent")));
    save_control(&sessions, &child_record("parent", Some("child")));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let stranger = session("stranger");
    let reader = consumer("parent-turn");

    let refused = block_on(manager.page(&harness.host(), route(&child, &reader, &stranger), None, limit(8)));

    assert_eq!(refused, Err(Error::InvalidRecord));
}

#[test]
fn a_parent_in_the_middle_of_a_turn_is_told_to_wait() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let parent = session("parent");
    let reader = consumer("parent-turn");

    block_on(async {
        manager
            .publish(
                &harness.host(),
                &child,
                message("d1", "child", "parent", "the first thing"),
            )
            .await
            .expect("a published delivery");
        let projection = manager
            .prepare_parent_boundary(
                &harness.host(),
                route(&child, &reader, &parent),
                ParentDeliveryState::Running,
                None,
            )
            .await
            .expect("a projection");

        assert_eq!(projection, BoundaryProjection::Wait);
    });
}

#[test]
fn a_parent_between_turns_is_given_the_context_and_stops_being_given_it_once_acknowledged() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let parent = session("parent");
    let reader = consumer("parent-turn");

    block_on(async {
        manager
            .publish(
                &harness.host(),
                &child,
                message("d1", "child", "parent", "the first thing"),
            )
            .await
            .expect("a published delivery");
        let projection = manager
            .prepare_parent_boundary(
                &harness.host(),
                route(&child, &reader, &parent),
                ParentDeliveryState::TurnBoundary,
                None,
            )
            .await
            .expect("a projection");

        let BoundaryProjection::Inject {
            context,
            acknowledgement,
            ..
        } = projection
        else {
            panic!("a parent between turns is given what its child said");
        };
        assert!(context.contains("the first thing"));
        assert_eq!(acknowledgement.sequence, 1);

        manager
            .acknowledge_parent_boundary(&harness.host(), route(&child, &reader, &parent), &acknowledgement)
            .await
            .expect("an acknowledged injection");
        let again = manager
            .prepare_parent_boundary(
                &harness.host(),
                route(&child, &reader, &parent),
                ParentDeliveryState::TurnBoundary,
                None,
            )
            .await
            .expect("a projection");

        assert_eq!(again, BoundaryProjection::Wait);
    });
}

#[test]
fn a_page_read_at_a_generation_the_record_has_moved_on_from_is_refused() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let parent = session("parent");
    let reader = consumer("parent-turn");

    block_on(async {
        manager
            .publish(
                &harness.host(),
                &child,
                message("d1", "child", "parent", "the first thing"),
            )
            .await
            .expect("a published delivery");
        let refused = manager
            .page(&harness.host(), route(&child, &reader, &parent), Some(99), limit(8))
            .await;

        assert_eq!(refused, Err(Error::StaleCursor));
    });
}

#[test]
fn a_captured_reporting_policy_says_when_the_first_report_falls_due() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");

    let next_check_ms = block_on(manager.capture_work_policy(
        &harness.host(),
        &child,
        &operation("r-work"),
        reporting_policy(Some(1_000)),
        UnixMillis::new(1_000),
    ))
    .expect("a captured policy");

    assert_eq!(next_check_ms, Some(UnixMillis::new(2_000)));
}

#[test]
fn a_report_that_is_not_due_yet_answers_when_it_will_be() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");

    block_on(async {
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");
        let outcome = manager
            .poll(&harness.host(), &child, &operation("r-work"), UnixMillis::new(1_500))
            .await
            .expect("a poll");

        assert_eq!(outcome, PollOutcome::Pending(UnixMillis::new(2_000)));
    });
}

#[test]
fn a_report_that_has_come_due_is_written_into_the_record() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let parent = session("parent");
    let reader = consumer("parent-turn");

    block_on(async {
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");
        let outcome = manager
            .poll(&harness.host(), &child, &operation("r-work"), UnixMillis::new(2_000))
            .await
            .expect("a poll");

        assert_eq!(
            outcome,
            PollOutcome::Emitted {
                coalesced_ticks: 1,
                next_check_ms: Some(UnixMillis::new(3_000)),
            }
        );
        let page = manager
            .page(&harness.host(), route(&child, &reader, &parent), None, limit(8))
            .await
            .expect("a page");
        assert_eq!(page.deliveries.len(), 1);
        assert!(matches!(
            page.deliveries[0].payload,
            DeliveryPayload::Interval {
                state: State::Running,
                ..
            }
        ));
    });
}

#[test]
fn a_report_missed_for_several_turns_of_the_clock_stands_for_all_of_them() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");

    block_on(async {
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");
        let outcome = manager
            .poll(&harness.host(), &child, &operation("r-work"), UnixMillis::new(5_000))
            .await
            .expect("a poll");

        assert_eq!(
            outcome,
            PollOutcome::Emitted {
                coalesced_ticks: 4,
                next_check_ms: Some(UnixMillis::new(6_000)),
            }
        );
    });
}

#[test]
fn polling_work_that_is_not_in_the_queue_ends_its_reports() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");

    block_on(async {
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");
        let outcome = manager
            .poll(&harness.host(), &child, &operation("r-work"), UnixMillis::new(2_000))
            .await
            .expect("a poll");

        assert_eq!(outcome, PollOutcome::Stopped);
    });
}

#[test]
fn polling_an_archived_child_ends_every_report() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");

    block_on(async {
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");
        let mut archived = work_record("r-work", QueueStatus::Completed, 4_000);
        archived.state = State::Archived;
        archived.archived_from = Some(State::Idle);
        store_control(&sessions, &archived).await;

        let outcome = manager
            .poll(&harness.host(), &child, &operation("r-work"), UnixMillis::new(2_000))
            .await
            .expect("a poll");

        assert_eq!(outcome, PollOutcome::Stopped);
    });
}

#[test]
fn polling_work_nobody_asked_to_be_told_about_reports_nothing() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);

    let outcome = block_on(manager.poll(
        &harness.host(),
        &session("child"),
        &operation("r-work"),
        UnixMillis::new(2_000),
    ))
    .expect("a poll");

    assert_eq!(outcome, PollOutcome::Inactive);
}

#[test]
fn a_policy_with_no_interval_reports_nothing() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");

    block_on(async {
        let next_check_ms = manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(None),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");
        assert_eq!(next_check_ms, None);

        let outcome = manager
            .poll(&harness.host(), &child, &operation("r-work"), UnixMillis::new(2_000))
            .await
            .expect("a poll");

        assert_eq!(outcome, PollOutcome::Inactive);
    });
}

#[test]
fn stopping_the_reports_leaves_nothing_to_poll() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");

    block_on(async {
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");
        manager
            .stop_and_compact_notifications(&harness.host(), &child)
            .await
            .expect("the reports stopped");

        let outcome = manager
            .poll(&harness.host(), &child, &operation("r-work"), UnixMillis::new(2_000))
            .await
            .expect("a poll");

        assert_eq!(outcome, PollOutcome::Inactive);
    });
}

#[test]
fn stopping_the_reports_of_a_child_that_has_none_is_not_an_error() {
    let harness = Harness::new();
    let sessions = family();
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);

    let stopped = block_on(manager.stop_and_compact_notifications(&harness.host(), &session("child")));

    assert_eq!(stopped, Ok(()));
}

#[test]
fn work_that_ended_gets_the_ending_delivery_the_control_record_says_it_should_have() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let injected = Injected::new(&sessions);
    let manager = Manager::with_persistence(&injected);
    let child = session("child");
    let parent = session("parent");
    let reader = consumer("parent-turn");

    block_on(async {
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");
        let ended = work_record("r-work", QueueStatus::Completed, 4_000);
        store_control(&sessions, &ended).await;

        let outcome = manager
            .poll(&harness.host(), &child, &operation("r-work"), UnixMillis::new(5_000))
            .await
            .expect("a poll");

        assert_eq!(outcome, PollOutcome::Stopped);
        let page = manager
            .page(&harness.host(), route(&child, &reader, &parent), None, limit(8))
            .await
            .expect("a page");
        assert_eq!(page.deliveries.len(), 1);
        assert_eq!(
            page.deliveries[0].payload,
            DeliveryPayload::Terminal(TerminalState::Completed)
        );
        assert_eq!(page.deliveries[0].timestamp_ms, UnixMillis::new(4_000));
    });
}

#[test]
fn reconciling_the_same_ending_twice_writes_it_once() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let child = session("child");

    block_on(async {
        let injected = Injected::new(&sessions);
        let manager = Manager::with_persistence(&injected);
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");

        let ended = work_record("r-work", QueueStatus::Completed, 4_000);

        let mut capability = sessions
            .open_subagent_control_writable(&child)
            .await
            .expect("a writable subagent branch");
        let mut store = communication_store::Store::new(&mut capability, child.clone());
        let first = reconcile_terminals_locked(&mut store, &ended, &harness.tracer)
            .await
            .expect("a reconciliation");
        let second = reconcile_terminals_locked(&mut store, &ended, &harness.tracer)
            .await
            .expect("a second reconciliation");

        assert_eq!(first, 1);
        assert_eq!(second, 0);
    });
}

#[test]
fn work_that_ended_with_no_event_saying_when_is_a_record_trogonai_did_not_write() {
    let harness = Harness::new();
    let sessions = store_holding(&["parent", "child"]);
    save_control(&sessions, &running_record("r-work"));
    let child = session("child");

    block_on(async {
        let injected = Injected::new(&sessions);
        let manager = Manager::with_persistence(&injected);
        manager
            .capture_work_policy(
                &harness.host(),
                &child,
                &operation("r-work"),
                reporting_policy(Some(1_000)),
                UnixMillis::new(1_000),
            )
            .await
            .expect("a captured policy");

        let mut ended = child_record("child", Some("parent"));
        ended.queue = vec![queued("r-work", "parent", QueueStatus::Completed)];

        let mut capability = sessions
            .open_subagent_control_writable(&child)
            .await
            .expect("a writable subagent branch");
        let mut store = communication_store::Store::new(&mut capability, child.clone());
        let refused = reconcile_terminals_locked(&mut store, &ended, &harness.tracer).await;

        assert_eq!(refused, Err(Error::InvalidRecord));
    });
}

#[test]
fn a_child_with_no_record_has_no_approvals_to_resolve() {
    let harness = Harness::new();
    let sessions = family();
    let child = session("child");

    block_on(async {
        let mut capability = sessions
            .open_subagent_control_writable(&child)
            .await
            .expect("a writable subagent branch");
        let mut store = communication_store::Store::new(&mut capability, child.clone());
        let record = child_record("child", Some("parent"));

        assert_eq!(
            reconcile_approvals_locked(&mut store, &record, UnixMillis::new(9))
                .await
                .expect("a reconciliation"),
            0
        );
        assert_eq!(
            invalidate_approvals_locked(&mut store, &child, Invalidation::Cancelled, UnixMillis::new(9))
                .await
                .expect("an invalidation"),
            0
        );
    });
    drop(harness);
}

#[test]
fn a_queued_turn_that_has_not_started_says_nothing_about_what_the_child_is_doing() {
    assert_eq!(notification_state(QueueStatus::Pending), None);
    assert_eq!(notification_state(QueueStatus::Running), Some(State::Running));
    assert_eq!(
        notification_state(QueueStatus::AwaitingApproval),
        Some(State::AwaitingApproval)
    );
    assert_eq!(notification_state(QueueStatus::Completed), Some(State::Completed));
    assert_eq!(notification_state(QueueStatus::Failed), Some(State::Failed));
    assert_eq!(notification_state(QueueStatus::Cancelled), Some(State::Cancelled));
    assert_eq!(notification_state(QueueStatus::Interrupted), Some(State::Interrupted));
}

#[test]
fn the_last_transition_into_a_status_is_when_the_work_reached_it() {
    let events = vec![
        transition("r-work", QueueStatus::Completed, 100),
        transition("s-work", QueueStatus::Completed, 200),
        transition("r-work", QueueStatus::Completed, 300),
    ];

    assert_eq!(
        terminal_transition_timestamp(&events, &operation("r-work"), QueueStatus::Completed),
        Some(UnixMillis::new(300))
    );
    assert_eq!(
        terminal_transition_timestamp(&events, &operation("t-work"), QueueStatus::Completed),
        None
    );
    assert_eq!(
        terminal_transition_timestamp(&events, &operation("r-work"), QueueStatus::Failed),
        None
    );
}

#[test]
fn queued_work_is_found_by_the_name_the_manager_gave_it() {
    let queue = vec![
        queued("r-work", "parent", QueueStatus::Running),
        queued("s-work", "parent", QueueStatus::Pending),
    ];

    assert_eq!(
        find_queued_work(&queue, &operation("s-work")).map(|message| message.status),
        Some(QueueStatus::Pending)
    );
    assert_eq!(find_queued_work(&queue, &operation("t-work")), None);
}

#[test]
fn every_refusal_has_a_spelling_a_trace_line_can_carry() {
    assert_eq!(Error::LockBusy.name(), "LockBusy");
    assert_eq!(Error::InvalidRecord.name(), "InvalidRecord");
    assert_eq!(Error::from(MutationError::ReplayExpired), Error::OperationReplayExpired);
    assert_eq!(Error::from(MutationError::StaleCursor), Error::StaleCursor);
    assert_eq!(Error::from(MutationError::InvalidDelivery), Error::InvalidRequest);
    assert_eq!(Error::from(MutationError::CapacityExceeded), Error::CapacityExceeded);
    assert_eq!(Error::from(control_store::LoadError::NotFound), Error::InvalidRequest);
    assert_eq!(
        Error::from(communication_store::LoadError::NotFound),
        Error::StoreUnavailable
    );
    assert_eq!(Error::from(RenderError), Error::ContextTooLarge);
}
