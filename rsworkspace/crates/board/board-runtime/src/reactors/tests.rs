//! Crash-resume and concurrency tests for the board reactors. Faults are keyed by board, so every
//! test uses its own board id.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_nats::jetstream;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    reactor::{
        ReactorEventCase,
        v1::{self, ReactorEvent},
    },
    schedule::{ScheduleSpec, ScheduleStatus, ScheduleTarget},
    thread::{Content, Labels, ThreadAction},
    watcher::{Target, Watcher},
};
use tokio::sync::Barrier;

use super::{
    FaultPoint, ProcessManager, ReactorKind,
    constants::STREAM,
    fault_test_hook::{self, Action, Fault},
};
use crate::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed},
    schedules::Schedules,
    test_support::Server,
    watchers::{DeliveryOutcome, Egress, Watchers},
};

const SCH: &str = "sch-01jd0000000000000000000002";
const THREAD: &str = "thr-01jd0000000000000000000001";
const TARGET: &str = "board.watchers.targets.reactors";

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

#[tokio::test]
async fn a_watcher_that_crashed_after_delivering_settles_without_a_second_message() {
    let board = "brd-01jd0000000000000000000a04";
    let (server, store, who) = started(board).await;
    let mut captured = watched(&server, &store, board, &who).await;
    let watchers = Watchers::with_egress(&store, egress()).await.unwrap();
    let fault = crash(board, FaultPoint::Ran);
    assert!(watcher_step(&watchers, board, &who).await.is_err());
    drop(fault);
    let resumed = Watchers::with_egress(&store, egress()).await.unwrap();
    assert_eq!(
        watcher_step(&resumed, board, &who).await.unwrap(),
        DeliveryOutcome::Delivered
    );
    // Later steps only pass events the watcher does not deliver.
    while watcher_step(&resumed, board, &who).await.unwrap() != DeliveryOutcome::Idle {}
    assert_eq!(captured.info().await.unwrap().state.messages, 1);
    let events = reactor_events(&store, board, ReactorKind::Watchers).await;
    assert_eq!(issued(&events).len(), 1);
    let delivered = settled(&events)
        .iter()
        .filter(|settled| settled.outcome.as_known() == Some(v1::StepOutcome::STEP_OUTCOME_DELIVERED))
        .count();
    assert_eq!(delivered, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_watcher_workers_record_one_delivery() {
    let board = "brd-01jd0000000000000000000a05";
    let (server, store, who) = started(board).await;
    let mut captured = watched(&server, &store, board, &who).await;
    let first = Watchers::with_egress(&store, egress()).await.unwrap();
    let second = Watchers::with_egress(&store, egress()).await.unwrap();
    let _barrier = fault_test_hook::install(Fault {
        board: board.to_owned(),
        point: FaultPoint::Observed,
        action: Action::Wait(Arc::new(Barrier::new(2))),
    });
    let (left, right) = tokio::join!(watcher_step(&first, board, &who), watcher_step(&second, board, &who));
    assert_eq!(left.unwrap(), DeliveryOutcome::Delivered);
    assert_eq!(right.unwrap(), DeliveryOutcome::Delivered);
    assert_eq!(captured.info().await.unwrap().state.messages, 1);
    let events = reactor_events(&store, board, ReactorKind::Watchers).await;
    assert_eq!(issued(&events).len(), 1);
    let delivered = settled(&events)
        .iter()
        .filter(|settled| settled.outcome.as_known() == Some(v1::StepOutcome::STEP_OUTCOME_DELIVERED))
        .count();
    assert_eq!(delivered, 1);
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
