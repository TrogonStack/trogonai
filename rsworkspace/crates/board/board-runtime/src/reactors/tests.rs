//! Crash-resume and concurrency tests for the board reactors. Faults are keyed by board, so every
//! test uses its own board id.

use std::{
    num::{NonZeroU32, NonZeroU64},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_nats::{Subscriber, jetstream};
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    reactor::{
        Lane, ReactorEventCase,
        v1::{self, ReactorEvent},
    },
    schedule::{ScheduleSpec, ScheduleStatus, ScheduleTarget},
    thread::{Content, Labels, ThreadAction},
    watcher::{Target, Watcher},
};
use futures_util::StreamExt;
use tokio::sync::Barrier;

use super::{
    FaultPoint, ProcessManager, ReactorKind,
    constants::STREAM,
    fault_test_hook::{self, Action, Fault, Pause},
};
use crate::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed},
    schedules::Schedules,
    test_support::Server,
    watchers::{DeliveryOutcome, Egress, Watchers, delivery_id},
};

const SCH: &str = "sch-01jd0000000000000000000002";
const THREAD: &str = "thr-01jd0000000000000000000001";
const TARGET: &str = "board.watchers.targets.reactors";
/// How long a send counter waits for one more send before it concludes there are no more.
const QUIET: Duration = Duration::from_millis(300);

fn caller() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("ada".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [
                Permission::Read,
                Permission::Post,
                Permission::Label,
                Permission::Manage,
            ]
            .into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: Some("ops".into()),
    }
}

async fn started(board: &str) -> (Server, Store, Caller) {
    let server = Server::start().await;
    let store = Box::pin(Store::open(server.jetstream().await)).await.unwrap();
    let who = caller();
    store
        .mutate_board(
            board,
            &who,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await
        .unwrap();
    (server, store, who)
}

/// Creates a one-shot schedule that is already due.
async fn due_schedule(store: &Store, board: &str, who: &Caller) -> Schedules {
    let schedules = Box::pin(Schedules::open(store)).await.unwrap();
    let now: u64 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap();
    let spec = ScheduleSpec {
        first_at_ms: now - 1000,
        every_ms: None,
        times: None,
        until_ms: None,
        target: ScheduleTarget::Post {
            channel: "dev".parse().unwrap(),
        },
        content: Content {
            markdown: "Review build".into(),
            ..Default::default()
        },
        labels: Labels::new(),
    };
    schedules.create(board, SCH, who, spec).await.unwrap();
    schedules
}

async fn posts(store: &Store, board: &str, who: &Caller) -> usize {
    let filter = EventFilter {
        kinds: ["message.posted".into()].into(),
        ..Default::default()
    };
    Box::pin(Feed::new(store).read(board, &who.access, None, &filter, 10))
        .await
        .unwrap()
        .len()
}

async fn reactor_events(store: &Store, board: &str, kind: ReactorKind) -> Vec<ReactorEvent> {
    ProcessManager::open(store, kind)
        .await
        .unwrap()
        .events(board)
        .await
        .unwrap()
}

fn issued(events: &[ReactorEvent]) -> Vec<&v1::CommandIssued> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            Some(ReactorEventCase::Issued(issued)) => Some(issued.as_ref()),
            _ => None,
        })
        .collect()
}

fn settled(events: &[ReactorEvent]) -> Vec<&v1::StepSettled> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            Some(ReactorEventCase::Settled(settled)) => Some(settled.as_ref()),
            _ => None,
        })
        .collect()
}

fn crash(board: &str, point: FaultPoint) -> fault_test_hook::Installed {
    fault_test_hook::install(Fault {
        board: board.to_owned(),
        point,
        action: Action::Crash,
    })
}

#[tokio::test]
async fn a_schedule_that_crashed_after_posting_resumes_as_delivered() {
    let board = "brd-01jd0000000000000000000a01";
    let (_server, store, who) = started(board).await;
    let schedules = due_schedule(&store, board, &who).await;
    let fault = crash(board, FaultPoint::Ran);
    let crashed = Box::pin(schedules.step(board, SCH, async |_| Ok(Some(who.clone())))).await;
    assert!(crashed.is_err());
    drop(fault);
    // The owner lost access after the message landed; the recorded delivery still settles.
    let resumed = Box::pin(Schedules::open(&store)).await.unwrap();
    let view = Box::pin(resumed.step(board, SCH, async |_| Ok(None))).await.unwrap();
    assert_eq!(view.delivered, 1);
    assert_eq!(view.status, ScheduleStatus::Finished);
    assert_eq!(posts(&store, board, &who).await, 1);
    let events = reactor_events(&store, board, ReactorKind::Schedules).await;
    let commands = issued(&events);
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].command.as_known(),
        Some(v1::ReactorCommand::REACTOR_COMMAND_DELIVER_OCCURRENCE)
    );
    assert_eq!(
        settled(&events)
            .iter()
            .map(|settled| settled.outcome.as_known())
            .collect::<Vec<_>>(),
        [Some(v1::StepOutcome::STEP_OUTCOME_DELIVERED)]
    );
}

#[tokio::test]
async fn a_schedule_that_crashed_after_recording_its_command_posts_once() {
    let board = "brd-01jd0000000000000000000a02";
    let (_server, store, who) = started(board).await;
    let schedules = due_schedule(&store, board, &who).await;
    let fault = crash(board, FaultPoint::Issued);
    let crashed = Box::pin(schedules.step(board, SCH, async |_| Ok(Some(who.clone())))).await;
    assert!(crashed.is_err());
    drop(fault);
    let resumed = Box::pin(Schedules::open(&store)).await.unwrap();
    let view = Box::pin(resumed.step(board, SCH, async |_| Ok(Some(who.clone()))))
        .await
        .unwrap();
    assert_eq!(view.delivered, 1);
    let again = Box::pin(resumed.step(board, SCH, async |_| Ok(Some(who.clone()))))
        .await
        .unwrap();
    assert_eq!(again.delivered, 1);
    assert_eq!(posts(&store, board, &who).await, 1);
    let events = reactor_events(&store, board, ReactorKind::Schedules).await;
    assert_eq!(issued(&events).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_schedule_workers_issue_and_post_an_occurrence_once() {
    let board = "brd-01jd0000000000000000000a03";
    let (_server, store, who) = started(board).await;
    let first = due_schedule(&store, board, &who).await;
    let second = Box::pin(Schedules::open(&store)).await.unwrap();
    // Both workers observe the due occurrence before either records a command.
    let _barrier = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Observed,
        action: Action::Wait(Arc::new(Barrier::new(2))),
    });
    let (left, right) = tokio::join!(
        Box::pin(first.step(board, SCH, async |_| Ok(Some(who.clone())))),
        Box::pin(second.step(board, SCH, async |_| Ok(Some(who.clone())))),
    );
    left.unwrap();
    right.unwrap();
    let view = Schedules::load(&store, board, SCH).await.unwrap();
    assert_eq!(view.delivered, 1);
    assert_eq!(posts(&store, board, &who).await, 1);
    let events = reactor_events(&store, board, ReactorKind::Schedules).await;
    assert_eq!(issued(&events).len(), 1);
}

fn outcomes_of(events: &[ReactorEvent]) -> Vec<Option<v1::StepOutcome>> {
    settled(events)
        .iter()
        .map(|settled| settled.outcome.as_known())
        .collect()
}

#[tokio::test]
async fn a_schedule_that_crashed_after_revoking_settles_as_revoked() {
    let board = "brd-01jd0000000000000000000a10";
    let (_server, store, who) = started(board).await;
    let schedules = due_schedule(&store, board, &who).await;
    // The owner lost access, so the step revokes the occurrence and crashes before settling.
    let fault = crash(board, FaultPoint::Ran);
    let crashed = Box::pin(schedules.step(board, SCH, async |_| Ok(None))).await;
    assert!(crashed.is_err());
    drop(fault);
    let resumed = Box::pin(Schedules::open(&store)).await.unwrap();
    let view = Box::pin(resumed.step(board, SCH, async |_| Ok(None))).await.unwrap();
    assert_eq!(view.status, ScheduleStatus::AccessRevoked);
    let events = reactor_events(&store, board, ReactorKind::Schedules).await;
    assert_eq!(outcomes_of(&events), [Some(v1::StepOutcome::STEP_OUTCOME_REVOKED)]);
    let lane = ProcessManager::open(&store, ReactorKind::Schedules)
        .await
        .unwrap()
        .lane(board, SCH)
        .await
        .unwrap();
    assert!(lane.pending.is_none(), "the revoked occurrence leaves the lane");
}

#[tokio::test]
async fn a_schedule_canceled_before_its_delivery_starts_settles_as_skipped_without_posting() {
    let board = "brd-01jd0000000000000000000a11";
    let (_server, store, who) = started(board).await;
    let schedules = due_schedule(&store, board, &who).await;
    let pause = Pause::new();
    let _paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Observed,
        action: Action::Pause(pause.clone()),
    });
    // The step decided to deliver, then the owner canceled the schedule before it started.
    let (stepped, canceled) = tokio::join!(
        Box::pin(schedules.step(board, SCH, async |_| Ok(Some(who.clone())))),
        async {
            pause.reached().await;
            let canceled = schedules.cancel(board, SCH, &who).await;
            pause.resume().await;
            canceled
        }
    );
    assert_eq!(canceled.unwrap().status, ScheduleStatus::Canceled);
    assert_eq!(stepped.unwrap().status, ScheduleStatus::Canceled);
    assert_eq!(posts(&store, board, &who).await, 0);
    let events = reactor_events(&store, board, ReactorKind::Schedules).await;
    assert_eq!(outcomes_of(&events), [Some(v1::StepOutcome::STEP_OUTCOME_SKIPPED)]);
}

/// Creates a schedule whose two occurrences are both already due.
async fn twice_due_schedule(store: &Store, board: &str, who: &Caller) -> Schedules {
    let schedules = Box::pin(Schedules::open(store)).await.unwrap();
    let now: u64 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap();
    let spec = ScheduleSpec {
        first_at_ms: now - 10_000,
        every_ms: NonZeroU64::new(1000),
        times: NonZeroU32::new(2),
        until_ms: None,
        target: ScheduleTarget::Post {
            channel: "dev".parse().unwrap(),
        },
        content: Content {
            markdown: "Review build".into(),
            ..Default::default()
        },
        labels: Labels::new(),
    };
    schedules.create(board, SCH, who, spec).await.unwrap();
    schedules
}

async fn schedule_lane(store: &Store, board: &str) -> Lane {
    ProcessManager::open(store, ReactorKind::Schedules)
        .await
        .unwrap()
        .lane(board, SCH)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_step_that_read_before_the_schedule_moved_on_never_skips_the_next_occurrence() {
    let board = "brd-01jd0000000000000000000a12";
    let (_server, store, who) = started(board).await;
    let slow = twice_due_schedule(&store, board, &who).await;
    let fast = Box::pin(Schedules::open(&store))
        .await
        .unwrap()
        .with_attempt_lease(Duration::ZERO);
    let pause = Pause::new();
    let _paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Read,
        action: Action::Pause(pause.clone()),
    });
    // The slow step read before the first occurrence was delivered. The fast step delivers it,
    // then records the second occurrence and crashes before posting it.
    let (slow, moved) = tokio::join!(
        Box::pin(slow.step(board, SCH, async |_| Ok(Some(who.clone())))),
        async {
            pause.reached().await;
            let first = Box::pin(fast.step(board, SCH, async |_| Ok(Some(who.clone())))).await;
            let fault = crash(board, FaultPoint::Issued);
            let second = Box::pin(fast.step(board, SCH, async |_| Ok(Some(who.clone())))).await;
            drop(fault);
            pause.resume().await;
            (first, second)
        }
    );
    assert_eq!(moved.0.unwrap().delivered, 1);
    assert!(moved.1.is_err());
    slow.unwrap();
    let resumed = Box::pin(Schedules::open(&store)).await.unwrap();
    let view = Box::pin(resumed.step(board, SCH, async |_| Ok(Some(who.clone()))))
        .await
        .unwrap();
    assert_eq!(view.delivered, 2);
    assert_eq!(view.status, ScheduleStatus::Finished);
    assert_eq!(posts(&store, board, &who).await, 2);
    let events = reactor_events(&store, board, ReactorKind::Schedules).await;
    assert!(!outcomes_of(&events).contains(&Some(v1::StepOutcome::STEP_OUTCOME_SKIPPED)));
}

#[tokio::test]
async fn a_step_refused_because_another_started_the_occurrence_leaves_it_pending() {
    let board = "brd-01jd0000000000000000000a13";
    let (_server, store, who) = started(board).await;
    let schedules = due_schedule(&store, board, &who).await;
    let lapsed = Box::pin(Schedules::open(&store))
        .await
        .unwrap()
        .with_attempt_lease(Duration::ZERO);
    let fault = crash(board, FaultPoint::Issued);
    assert!(
        Box::pin(lapsed.step(board, SCH, async |_| Ok(Some(who.clone()))))
            .await
            .is_err()
    );
    drop(fault);
    let pause = Pause::new();
    let _paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Observed,
        action: Action::Pause(pause.clone()),
    });
    let starter = Box::pin(Schedules::open(&store)).await.unwrap();
    // The held step resumes the recorded delivery after the starter started it and crashed
    // before posting, so its Started is refused while the occurrence is live.
    let (held, started) = tokio::join!(
        Box::pin(schedules.step(board, SCH, async |_| Ok(Some(who.clone())))),
        async {
            pause.reached().await;
            let fault = crash(board, FaultPoint::Began);
            let started = Box::pin(starter.step(board, SCH, async |_| Ok(Some(who.clone())))).await;
            drop(fault);
            pause.resume().await;
            started
        }
    );
    assert!(started.is_err());
    held.unwrap();
    assert!(schedule_lane(&store, board).await.pending.is_some());
    let resumed = Box::pin(Schedules::open(&store)).await.unwrap();
    let view = Box::pin(resumed.step(board, SCH, async |_| Ok(Some(who.clone()))))
        .await
        .unwrap();
    assert_eq!(view.delivered, 1);
    assert_eq!(view.status, ScheduleStatus::Finished);
    assert_eq!(posts(&store, board, &who).await, 1);
    let events = reactor_events(&store, board, ReactorKind::Schedules).await;
    assert_eq!(outcomes_of(&events), [Some(v1::StepOutcome::STEP_OUTCOME_DELIVERED)]);
}

#[tokio::test]
async fn a_step_never_skips_an_attempt_another_step_holds_the_lease_on() {
    let board = "brd-01jd0000000000000000000a14";
    let (_server, store, who) = started(board).await;
    let holder = due_schedule(&store, board, &who).await;
    let other = Box::pin(Schedules::open(&store)).await.unwrap();
    let pause = Pause::new();
    let _paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Issued,
        action: Action::Pause(pause.clone()),
    });
    // The holder recorded the delivery and is still inside its lease when the owner cancels
    // the schedule and another step reconciles the lane.
    let (held, reconciled) = tokio::join!(
        Box::pin(holder.step(board, SCH, async |_| Ok(Some(who.clone())))),
        async {
            pause.reached().await;
            other.cancel(board, SCH, &who).await.unwrap();
            let reconciled = Box::pin(other.step(board, SCH, async |_| Ok(Some(who.clone())))).await;
            let pending = schedule_lane(&store, board).await.pending;
            pause.resume().await;
            (reconciled, pending)
        }
    );
    assert_eq!(reconciled.0.unwrap().status, ScheduleStatus::Canceled);
    assert!(
        reconciled.1.is_some(),
        "the held attempt stays pending inside its lease"
    );
    assert_eq!(held.unwrap().status, ScheduleStatus::Canceled);
    assert_eq!(posts(&store, board, &who).await, 0);
    let events = reactor_events(&store, board, ReactorKind::Schedules).await;
    assert_eq!(outcomes_of(&events), [Some(v1::StepOutcome::STEP_OUTCOME_SKIPPED)]);
    assert!(schedule_lane(&store, board).await.pending.is_none());
}

/// Runs one reconciliation tick the way the server does: every due schedule steps once.
async fn tick(schedules: &Schedules, who: &Caller) {
    let due = schedules.due().await;
    assert!(due.is_ok(), "the tick lists due schedules: {due:?}");
    for (board, id) in due.unwrap_or_default() {
        let _ = Box::pin(schedules.step(&board, &id, async |_| Ok(Some(who.clone())))).await;
    }
}

#[tokio::test]
async fn a_command_a_crash_left_pending_settles_on_a_later_tick_once_its_lease_lapses() {
    let board = "brd-01jd0000000000000000000a17";
    let (_server, store, who) = started(board).await;
    let schedules = due_schedule(&store, board, &who).await;
    let lease = Duration::from_secs(1);
    let crashed = Box::pin(Schedules::open(&store))
        .await
        .unwrap()
        .with_attempt_lease(lease);
    let fault = crash(board, FaultPoint::Issued);
    assert!(
        Box::pin(crashed.step(board, SCH, async |_| Ok(Some(who.clone()))))
            .await
            .is_err()
    );
    drop(fault);
    // The owner cancels the occurrence the crashed step recorded a delivery for. A tick inside
    // the lease cannot tell the crashed step from a slow one, so it leaves the command pending.
    schedules.cancel(board, SCH, &who).await.unwrap();
    tick(&schedules, &who).await;
    tokio::time::sleep(lease).await;
    tick(&schedules, &who).await;
    let lane = schedule_lane(&store, board).await;
    assert!(lane.pending.is_none(), "a tick after the lease settles the command");
    assert_eq!(lane.outcome, Some(board_domain::reactor::StepOutcome::Skipped));
    assert_eq!(posts(&store, board, &who).await, 0);
    tick(&schedules, &who).await;
    assert!(schedules.due().await.is_ok_and(|due| due.is_empty()));
}

#[tokio::test]
async fn a_step_that_read_an_occurrence_before_its_timer_was_retired_never_leaves_a_command_behind() {
    let board = "brd-01jd0000000000000000000a18";
    let (_server, store, who) = started(board).await;
    let slow = due_schedule(&store, board, &who).await;
    let ticker = Box::pin(Schedules::open(&store)).await.unwrap();
    let pause = Pause::new();
    let _paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Observed,
        action: Action::Pause(pause.clone()),
    });
    // The slow step decided to deliver, then the owner canceled the schedule and a tick retired
    // its timer before the slow step recorded the delivery. The slow step then crashes right
    // after recording it, if the lane still lets it record one.
    let fault = crash(board, FaultPoint::Issued);
    let (_stepped, ()) = tokio::join!(
        Box::pin(slow.step(board, SCH, async |_| Ok(Some(who.clone())))),
        async {
            pause.reached().await;
            ticker.cancel(board, SCH, &who).await.unwrap();
            tick(&ticker, &who).await;
            pause.resume().await;
        }
    );
    drop(fault);
    tick(&ticker, &who).await;
    assert!(
        schedule_lane(&store, board).await.pending.is_none(),
        "no command is left pending without a timer to settle it"
    );
    assert_eq!(posts(&store, board, &who).await, 0);
}

/// Registers a watcher whose NATS target a JetStream stream captures, deduplicating on
/// `Nats-Msg-Id`, then posts one message for it.
async fn watched(server: &Server, store: &Store, board: &str, who: &Caller) -> jetstream::stream::Stream {
    let js = server.jetstream().await;
    let captured = js
        .create_stream(jetstream::stream::Config {
            name: "REACTOR_TARGET".into(),
            subjects: vec![TARGET.into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let watcher = Watcher {
        id: "notifications".into(),
        owner: who.owner(),
        filter: EventFilter {
            kinds: ["message.posted".into()].into(),
            ..Default::default()
        },
        target: Target::Nats(TARGET.into()),
    };
    store
        .mutate_board(board, who, BoardAction::RegisterWatcher(Box::new(watcher)))
        .await
        .unwrap();
    let post = ThreadAction::Post {
        channel: "dev".into(),
        content: Content {
            markdown: "Review build".into(),
            ..Default::default()
        },
        labels: Labels::new(),
    };
    store.write_message(board, who, THREAD, None, post).await.unwrap();
    captured
}

async fn watcher_step(watchers: &Watchers, board: &str, who: &Caller) -> anyhow::Result<DeliveryOutcome> {
    Box::pin(watchers.step(
        board,
        "notifications",
        async |_| Ok(Some(who.access.clone())),
        3,
        Duration::ZERO,
    ))
    .await
}

fn egress() -> Egress {
    Egress::new(["board.watchers.targets"], []).unwrap()
}

/// Subscribes to the watcher target, so a test counts every send a worker makes, including the
/// copies a capturing stream would drop as duplicates.
async fn sends(server: &Server) -> Subscriber {
    let client = server.jetstream().await.client();
    let subscriber = client.subscribe(TARGET).await.unwrap();
    client.flush().await.unwrap();
    subscriber
}

/// The delivery id of every send received so far, in order.
async fn sent(subscriber: &mut Subscriber) -> Vec<String> {
    let mut ids = Vec::new();
    while let Ok(Some(message)) = tokio::time::timeout(QUIET, subscriber.next()).await {
        let id = message.headers.as_ref().and_then(|headers| headers.get("Nats-Msg-Id"));
        ids.push(id.unwrap().as_str().to_owned());
    }
    ids
}

fn outcomes(events: &[ReactorEvent], outcome: v1::StepOutcome) -> Vec<String> {
    settled(events)
        .iter()
        .filter(|settled| settled.outcome.as_known() == Some(outcome))
        .map(|settled| settled.step.clone())
        .collect()
}

async fn post(store: &Store, board: &str, who: &Caller, thread: &str) {
    let post = ThreadAction::Post {
        channel: "dev".into(),
        content: Content::default(),
        labels: Labels::new(),
    };
    store.write_message(board, who, thread, None, post).await.unwrap();
}

#[tokio::test]
async fn a_watcher_that_crashed_after_delivering_resends_under_the_same_delivery_id() {
    let board = "brd-01jd0000000000000000000a04";
    let (server, store, who) = started(board).await;
    let mut captured = watched(&server, &store, board, &who).await;
    let mut sends = sends(&server).await;
    let crashed = Watchers::with_egress(&store, egress())
        .await
        .unwrap()
        .with_attempt_lease(Duration::ZERO);
    let fault = crash(board, FaultPoint::Ran);
    assert!(watcher_step(&crashed, board, &who).await.is_err());
    drop(fault);
    let resumed = Watchers::with_egress(&store, egress()).await.unwrap();
    assert_eq!(
        watcher_step(&resumed, board, &who).await.unwrap(),
        DeliveryOutcome::Delivered
    );
    // Later steps only pass events the watcher does not deliver.
    while watcher_step(&resumed, board, &who).await.unwrap() != DeliveryOutcome::Idle {}
    // The send before the crash cannot be told from a lost one, so the event is sent again under
    // the same delivery id, and the capturing stream keeps one copy.
    let ids = sent(&mut sends).await;
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
    assert_eq!(captured.info().await.unwrap().state.messages, 1);
    let events = reactor_events(&store, board, ReactorKind::Watchers).await;
    assert_eq!(outcomes(&events, v1::StepOutcome::STEP_OUTCOME_DELIVERED).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_watcher_workers_send_a_delivery_once() {
    let board = "brd-01jd0000000000000000000a05";
    let (server, store, who) = started(board).await;
    let mut captured = watched(&server, &store, board, &who).await;
    let mut sends = sends(&server).await;
    let first = Watchers::with_egress(&store, egress()).await.unwrap();
    let second = Watchers::with_egress(&store, egress()).await.unwrap();
    let _barrier = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Observed,
        action: Action::Wait(Arc::new(Barrier::new(2))),
    });
    let (left, right) = tokio::join!(watcher_step(&first, board, &who), watcher_step(&second, board, &who));
    let outcomes = [left.unwrap(), right.unwrap()];
    assert!(outcomes.contains(&DeliveryOutcome::Delivered), "{outcomes:?}");
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, DeliveryOutcome::Delivered | DeliveryOutcome::Idle)),
        "{outcomes:?}"
    );
    assert_eq!(sent(&mut sends).await.len(), 1);
    assert_eq!(captured.info().await.unwrap().state.messages, 1);
    let events = reactor_events(&store, board, ReactorKind::Watchers).await;
    assert_eq!(issued(&events).len(), 1);
    assert_eq!(
        settled(&events)
            .iter()
            .filter(|settled| settled.outcome.as_known() == Some(v1::StepOutcome::STEP_OUTCOME_DELIVERED))
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_workers_resuming_a_crashed_delivery_send_it_once() {
    let board = "brd-01jd0000000000000000000a07";
    let (server, store, who) = started(board).await;
    watched(&server, &store, board, &who).await;
    let mut sends = sends(&server).await;
    let crashed = Watchers::with_egress(&store, egress())
        .await
        .unwrap()
        .with_attempt_lease(Duration::ZERO);
    let fault = crash(board, FaultPoint::Issued);
    assert!(watcher_step(&crashed, board, &who).await.is_err());
    drop(fault);
    let first = Watchers::with_egress(&store, egress()).await.unwrap();
    let second = Watchers::with_egress(&store, egress()).await.unwrap();
    // Both workers find the recorded command before either takes it over.
    let _barrier = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Resumed,
        action: Action::Wait(Arc::new(Barrier::new(2))),
    });
    let (left, right) = tokio::join!(watcher_step(&first, board, &who), watcher_step(&second, board, &who));
    let mut outcomes = [left.unwrap(), right.unwrap()];
    outcomes.sort_by_key(|outcome| *outcome == DeliveryOutcome::Idle);
    assert_eq!(outcomes, [DeliveryOutcome::Delivered, DeliveryOutcome::Idle]);
    assert_eq!(sent(&mut sends).await.len(), 1);
}

#[tokio::test]
async fn a_worker_never_takes_over_a_delivery_inside_its_lease() {
    let board = "brd-01jd0000000000000000000a08";
    let (server, store, who) = started(board).await;
    watched(&server, &store, board, &who).await;
    let mut sends = sends(&server).await;
    let holder = Watchers::with_egress(&store, egress()).await.unwrap();
    let other = Watchers::with_egress(&store, egress()).await.unwrap();
    let pause = Pause::new();
    let _paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Ran,
        action: Action::Pause(pause.clone()),
    });
    // The holder sent the event and has not settled it when another worker steps the lane.
    let (held, contended) = tokio::join!(watcher_step(&holder, board, &who), async {
        pause.reached().await;
        let contended = watcher_step(&other, board, &who).await;
        pause.resume().await;
        contended
    });
    assert_eq!(contended.unwrap(), DeliveryOutcome::Idle);
    assert_eq!(held.unwrap(), DeliveryOutcome::Delivered);
    assert_eq!(sent(&mut sends).await.len(), 1);
}

#[tokio::test]
async fn a_stale_observation_never_skips_a_newer_delivery() {
    let board = "brd-01jd0000000000000000000a09";
    let (server, store, who) = started(board).await;
    watched(&server, &store, board, &who).await;
    post(&store, board, &who, "thr-01jd0000000000000000000002").await;
    let mut sends = sends(&server).await;
    let stale = Watchers::with_egress(&store, egress()).await.unwrap();
    let current = Watchers::with_egress(&store, egress()).await.unwrap();
    let crashing = Watchers::with_egress(&store, egress())
        .await
        .unwrap()
        .with_attempt_lease(Duration::ZERO);
    let pause = Pause::new();
    let paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Observed,
        action: Action::Pause(pause.clone()),
    });
    // The stale worker observed the first event. Meanwhile another worker delivers it, and a
    // third records the second event and crashes before sending it.
    let (observed, ()) = tokio::join!(watcher_step(&stale, board, &who), async {
        pause.reached().await;
        assert_eq!(
            watcher_step(&current, board, &who).await.unwrap(),
            DeliveryOutcome::Delivered
        );
        let fault = crash(board, FaultPoint::Issued);
        assert!(watcher_step(&crashing, board, &who).await.is_err());
        drop(fault);
        pause.resume().await;
    });
    drop(paused);
    assert_eq!(observed.unwrap(), DeliveryOutcome::Idle);
    assert_eq!(
        watcher_step(&current, board, &who).await.unwrap(),
        DeliveryOutcome::Delivered
    );
    let events = reactor_events(&store, board, ReactorKind::Watchers).await;
    assert!(outcomes(&events, v1::StepOutcome::STEP_OUTCOME_SKIPPED).is_empty());
    let delivered = outcomes(&events, v1::StepOutcome::STEP_OUTCOME_DELIVERED);
    assert_eq!(delivered.len(), 2);
    let ids = sent(&mut sends).await;
    assert_eq!(ids.len(), 2);
    for (step, id) in delivered.iter().zip(&ids) {
        let cursor = crate::feed::Cursor(step.clone());
        assert_eq!(&delivery_id(board, "notifications", &cursor).unwrap(), id);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_attempt_never_resends_a_delivery_a_takeover_settled() {
    let board = "brd-01jd0000000000000000000a15";
    let (server, store, who) = started(board).await;
    watched(&server, &store, board, &who).await;
    let mut sends = sends(&server).await;
    let late = Watchers::with_egress(&store, egress())
        .await
        .unwrap()
        .with_attempt_lease(Duration::ZERO);
    let other = Watchers::with_egress(&store, egress()).await.unwrap();
    let pause = Pause::new();
    let _paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Issued,
        action: Action::Pause(pause.clone()),
    });
    // The late attempt recorded the delivery and stalled past its lease, so another worker took
    // it over and delivered it before the late attempt reached its send.
    let (stalled, taken) = tokio::join!(watcher_step(&late, board, &who), async {
        pause.reached().await;
        let taken = watcher_step(&other, board, &who).await;
        pause.resume().await;
        taken
    });
    assert_eq!(taken.unwrap(), DeliveryOutcome::Delivered);
    assert_eq!(stalled.unwrap(), DeliveryOutcome::Idle);
    assert_eq!(sent(&mut sends).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_delivery_backs_off_from_when_it_failed() {
    let board = "brd-01jd0000000000000000000a16";
    let (server, store, who) = started(board).await;
    watched(&server, &store, board, &who).await;
    let denied = Watchers::with_egress(&store, Egress::new(["board.elsewhere"], []).unwrap())
        .await
        .unwrap();
    let pause = Pause::new();
    let _paused = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Issued,
        action: Action::Pause(pause.clone()),
    });
    let backoff = Duration::from_secs(5);
    let (failed, resumed_at) = tokio::join!(
        Box::pin(denied.step(
            board,
            "notifications",
            async |_| Ok(Some(who.access.clone())),
            3,
            backoff,
        )),
        async {
            pause.reached().await;
            // The step spent this long between reading its clock and sending.
            tokio::time::sleep(Duration::from_secs(1)).await;
            let resumed_at: u64 = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis()
                .try_into()
                .unwrap();
            pause.resume().await;
            resumed_at
        }
    );
    assert_eq!(failed.unwrap(), DeliveryOutcome::Retry);
    let events = reactor_events(&store, board, ReactorKind::Watchers).await;
    let next_at = events
        .iter()
        .find_map(|event| match &event.event {
            Some(ReactorEventCase::Failed(failed)) => Some(failed.next_at_ms),
            _ => None,
        })
        .unwrap();
    assert!(
        next_at >= resumed_at + 5000,
        "the retry waits its full backoff after the failure"
    );
}

#[tokio::test]
async fn a_new_watcher_lane_resumes_from_its_legacy_delivery_cursor() {
    let board = "brd-01jd0000000000000000000a06";
    let (server, store, who) = started(board).await;
    let mut captured = watched(&server, &store, board, &who).await;
    let js = server.jetstream().await;
    let first = Watchers::with_egress(&store, egress()).await.unwrap();
    assert_eq!(
        watcher_step(&first, board, &who).await.unwrap(),
        DeliveryOutcome::Delivered
    );
    let events = reactor_events(&store, board, ReactorKind::Watchers).await;
    let delivered = issued(&events)[0].clone();
    // An older release kept the cursor in KV; the reactor stream has no lane yet.
    js.get_stream(STREAM).await.unwrap().purge().await.unwrap();
    let cursors = js
        .create_key_value(jetstream::kv::Config {
            bucket: "board-watcher-state".into(),
            history: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let legacy = serde_json::json!({"after": delivered.step, "retry": null});
    cursors
        .put(
            format!("{board}.{}", delivered.lane),
            serde_json::to_vec(&legacy).unwrap().into(),
        )
        .await
        .unwrap();
    let post = ThreadAction::Post {
        channel: "dev".into(),
        content: Content::default(),
        labels: Labels::new(),
    };
    store
        .write_message(board, &who, "thr-01jd0000000000000000000002", None, post)
        .await
        .unwrap();
    let resumed = Watchers::with_egress(&store, egress()).await.unwrap();
    while watcher_step(&resumed, board, &who).await.unwrap() != DeliveryOutcome::Idle {}
    let events = reactor_events(&store, board, ReactorKind::Watchers).await;
    let commands = issued(&events);
    assert_eq!(commands.len(), 1);
    assert_ne!(commands[0].step, delivered.step);
    assert_eq!(captured.info().await.unwrap().state.messages, 2);
}
