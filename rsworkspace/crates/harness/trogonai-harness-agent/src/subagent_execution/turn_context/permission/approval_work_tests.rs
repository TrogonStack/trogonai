use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Entropy, Timer};
use trogonai_harness_session::child_store::{Mode as ChildMode, SessionChildCapability};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::configuration::Configuration;
use trogonai_harness_subagent::control_store::{Record, Store};
use trogonai_harness_subagent::lifecycle::{Mode, State};
use trogonai_harness_subagent::name::SubagentName;
use trogonai_harness_subagent::notification::{NotificationPolicy, NotificationPolicyInput};
use trogonai_harness_subagent::queue::{QueueStatus, QueuedMessage};
use trogonai_harness_subagent::text::CancellationReason;
use trogonai_harness_subagent::work_events::{TransitionInput, append_revision};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use super::{ApprovalWorkError, ApprovalWorkMove, OperationId, move_queued_work};

pub(super) const CHILD: &str = "child";
pub(super) const PARENT: &str = "parent";
pub(super) const WORK: &str = "work";

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: NoEntropy,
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
            entropy: NoEntropy,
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

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("the test names a session")
}

fn operation(id: &str) -> OperationId {
    OperationId::new(id).expect("the test names an operation")
}

fn capability() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        ChildMode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

/// A record with one piece of work that arrived, started, and then went
/// wherever `status` says.
///
/// Built by replaying the moves rather than by writing the queue entry
/// down, because a record whose queue says a thing its events never say is
/// not one the runtime could have left behind, and the store refuses it.
pub(super) fn record_with_work(status: QueueStatus) -> Record {
    let mut record = Record {
        child_id: session(CHILD),
        generation: 0,
        parent_id: Some(session(PARENT)),
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new(CHILD).expect("the test names a subagent"),
            model: None,
            effort: None,
            permission_mode: trogonai_harness_contracts::permission::PermissionMode::Yolo,
            notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                .expect("a notification policy"),
            access: trogonai_harness_subagent::ChildAccess::Full,
            isolation: trogonai_harness_subagent::ChildIsolation::Shared,
        },
        state: State::Queued,
        archived_from: None,
        queue: vec![QueuedMessage::new(
            operation(WORK),
            session(PARENT),
            "work",
            UnixMillis::new(1),
        )],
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
        updated_at_ms: UnixMillis::new(1),
        worktree: None,
    };
    let cancelled = CancellationReason::new("the person said to stop".to_owned()).expect("the test names a reason");
    let mut moves = vec![
        (None, QueueStatus::Pending, None),
        (Some(QueueStatus::Pending), QueueStatus::Running, None),
    ];
    match status {
        QueueStatus::Running => {}
        QueueStatus::AwaitingApproval => moves.push((Some(QueueStatus::Running), QueueStatus::AwaitingApproval, None)),
        QueueStatus::Cancelled => moves.push((
            Some(QueueStatus::Running),
            QueueStatus::Cancelled,
            Some(cancelled.clone()),
        )),
        other => panic!("the test does not know how work reaches {other:?}"),
    }
    for (index, (previous, current, reason)) in moves.into_iter().enumerate() {
        append_revision(
            &mut record,
            &[TransitionInput {
                work_item_id: operation(WORK),
                previous,
                current,
                reason,
            }],
            UnixMillis::new(2 + index as i64),
        )
        .expect("the test does not exhaust the revisions");
    }
    record.queue[0].status = status;
    record.queue[0].cancellation_reason = (status == QueueStatus::Cancelled).then_some(cancelled);
    record.state = match status {
        QueueStatus::Running => State::Running,
        QueueStatus::AwaitingApproval => State::AwaitingApproval,
        _ => State::Idle,
    };
    record
}

fn seeded(capability: &mut SessionChildCapability, status: QueueStatus) -> Record {
    let record = record_with_work(status);
    assert!(
        record.semantics_hold(trogonai_harness_subagent::operation::OperationIdentityAuthority::Manager),
        "the seeded record must be one trogonai could have left behind"
    );
    let mut store = Store::new(capability, session(CHILD));
    block_on(store.save(&record)).expect("the test files a control record");
    record
}

fn moved(
    capability: &mut SessionChildCapability,
    harness: &Harness,
    work: &str,
    target: ApprovalWorkMove,
) -> Result<(), ApprovalWorkError> {
    let host = harness.host();
    let mut store = Store::new(capability, session(CHILD));
    block_on(move_queued_work(
        &mut store,
        &host,
        &operation(work),
        target,
        UnixMillis::new(9),
    ))
}

fn reloaded(capability: &mut SessionChildCapability) -> Record {
    let mut store = Store::new(capability, session(CHILD));
    block_on(store.load()).expect("the record the test filed")
}

#[test]
fn work_that_stops_for_a_person_is_written_down_as_waiting() {
    let harness = Harness::new();
    let mut capability = capability();
    let before = seeded(&mut capability, QueueStatus::Running).generation;

    assert_eq!(
        moved(&mut capability, &harness, WORK, ApprovalWorkMove::ToAwaitingApproval),
        Ok(())
    );

    let record = reloaded(&mut capability);
    assert_eq!(record.queue[0].status, QueueStatus::AwaitingApproval);
    assert_eq!(record.state, State::AwaitingApproval);
    assert_eq!(record.generation, before + 1);
}

#[test]
fn a_waiter_woken_twice_for_one_answer_moves_the_work_once() {
    let harness = Harness::new();
    let mut capability = capability();
    seeded(&mut capability, QueueStatus::AwaitingApproval);

    assert_eq!(
        moved(&mut capability, &harness, WORK, ApprovalWorkMove::ToRunning),
        Ok(())
    );
    let once = reloaded(&mut capability).generation;
    assert_eq!(
        moved(&mut capability, &harness, WORK, ApprovalWorkMove::ToRunning),
        Ok(())
    );

    let record = reloaded(&mut capability);
    assert_eq!(record.queue[0].status, QueueStatus::Running);
    assert_eq!(record.generation, once);
}

#[test]
fn an_answer_arriving_for_cancelled_work_does_not_restart_it() {
    let harness = Harness::new();
    let mut capability = capability();
    seeded(&mut capability, QueueStatus::Cancelled);

    assert_eq!(
        moved(&mut capability, &harness, WORK, ApprovalWorkMove::ToRunning),
        Err(ApprovalWorkError::StaleRequest)
    );
    assert_eq!(reloaded(&mut capability).queue[0].status, QueueStatus::Cancelled);
}

#[test]
fn work_the_record_never_queued_is_refused_rather_than_added() {
    let harness = Harness::new();
    let mut capability = capability();
    seeded(&mut capability, QueueStatus::Running);

    assert_eq!(
        moved(
            &mut capability,
            &harness,
            "other-work",
            ApprovalWorkMove::ToAwaitingApproval
        ),
        Err(ApprovalWorkError::StaleRequest)
    );

    let record = reloaded(&mut capability);
    assert_eq!(record.queue.len(), 1);
    assert_eq!(record.queue[0].status, QueueStatus::Running);
}
