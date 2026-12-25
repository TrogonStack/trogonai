//! Board's reactors driven the way a server runs them: by the scheduler's alarms and stored events.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use std::{
    collections::BTreeSet,
    num::{NonZeroU32, NonZeroU64},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_nats::jetstream;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    schedule::{ScheduleSpec, ScheduleStatus, ScheduleTarget},
    thread::{Content, Labels, ThreadAction},
    watcher::{Target, Watcher},
};
use board_runtime::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed},
    schedules::Schedules,
    watchers::{Egress, RetryPolicy, Watchers},
};
use futures_util::{StreamExt, TryStreamExt};
use tokio_util::sync::CancellationToken;

const BOARD: &str = "brd_01jd0000000000000000000000";
const SCH: &str = "sch_01jd0000000000000000000002";
const TARGET: &str = "board.watchers.targets.alarms";
const PATIENCE: Duration = Duration::from_secs(30);
const RETRY: RetryPolicy = RetryPolicy {
    limit: 3,
    initial_backoff: Duration::from_millis(200),
};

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
        profile: None,
    }
}

async fn setup() -> (common::Server, Store, Caller) {
    let server = common::Server::start().await;
    let store = Box::pin(Store::open(server.jetstream().await)).await.unwrap();
    let who = caller();
    store
        .mutate_board(
            BOARD,
            &who,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await
        .unwrap();
    (server, store, who)
}

fn content() -> Content {
    Content {
        markdown: "Review build".into(),
        ..Default::default()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn spec(first_at_ms: u64, every_ms: Option<u64>, times: Option<u32>) -> ScheduleSpec {
    ScheduleSpec {
        first_at_ms,
        every_ms: every_ms.and_then(NonZeroU64::new),
        times: times.and_then(NonZeroU32::new),
        until_ms: None,
        target: ScheduleTarget::Post {
            channel: "dev".parse().unwrap(),
        },
        content: content(),
        labels: Labels::new(),
    }
}

async fn post(store: &Store, who: &Caller, thread: &str) {
    let action = ThreadAction::Post {
        channel: "dev".into(),
        content: content(),
        labels: Default::default(),
    };
    store.write_message(BOARD, who, thread, None, action).await.unwrap();
}

/// Runs `reactor` until `until` finishes, and fails when that takes too long.
async fn while_running<T>(reactor: impl Future<Output = ()>, until: impl Future<Output = T>) -> T {
    tokio::select! {
        () = Box::pin(reactor) => panic!("the reactor stopped"),
        result = tokio::time::timeout(PATIENCE, Box::pin(until)) => result.expect("the reactor did not get there in time"),
    }
}

async fn run_schedules(schedules: &Schedules, who: &Caller) {
    let (scheduler, ()) = tokio::join!(
        Box::pin(schedules.run_scheduler(CancellationToken::new())),
        Box::pin(schedules.run(async |_: &str, _| Ok(Some(who.clone())))),
    );
    scheduler.unwrap();
}

async fn finished(schedules: &Schedules, who: &Caller, id: &str) -> u64 {
    loop {
        let view = schedules.get(BOARD, id, who).await.unwrap();
        if view.status == ScheduleStatus::Finished {
            return view.delivered;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits until `names` are the only consumers on a stream. A finished read deletes its own in the
/// background, long before the server would time it out.
async fn keeps_only(js: &jetstream::Context, stream: &str, names: &[&str]) {
    let expected: BTreeSet<_> = names.iter().map(|&name| name.to_owned()).collect();
    let handle = js.get_stream(stream).await.unwrap();
    let mut found = BTreeSet::new();
    for _ in 0..50 {
        found = handle.consumer_names().try_collect().await.unwrap();
        if found == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(found, expected, "consumers on {stream}");
}

#[tokio::test]
async fn the_scheduler_rings_every_occurrence_of_a_schedule() {
    let (_server, store, who) = setup().await;
    let schedules = Box::pin(Schedules::open(&store)).await.unwrap();
    let delivered = while_running(run_schedules(&schedules, &who), async {
        schedules
            .create(BOARD, SCH, &who, spec(now_ms() + 1500, Some(1000), Some(3)))
            .await
            .unwrap();
        finished(&schedules, &who, SCH).await
    })
    .await;
    assert_eq!(delivered, 3);
}

#[tokio::test]
async fn a_schedule_that_fell_due_long_ago_is_delivered_late() {
    let (_server, store, who) = setup().await;
    let schedules = Box::pin(Schedules::open(&store)).await.unwrap();
    // Nothing ran the scheduler when this fell due, an hour ago.
    schedules
        .create(BOARD, SCH, &who, spec(now_ms() - 3_600_000, None, None))
        .await
        .unwrap();
    let restarted = Box::pin(Schedules::open(&store)).await.unwrap();
    let delivered = while_running(run_schedules(&restarted, &who), finished(&restarted, &who, SCH)).await;
    assert_eq!(delivered, 1);
}

#[tokio::test]
async fn a_board_that_stops_hands_the_scheduler_over() {
    let (_server, store, who) = setup().await;
    let first = Box::pin(Schedules::open(&store)).await.unwrap();
    let second = Box::pin(Schedules::open(&store)).await.unwrap();
    let stop = CancellationToken::new();
    let first_stops = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        stop.cancel();
    };
    let (stopped, ()) = tokio::join!(Box::pin(first.run_scheduler(stop.clone())), first_stops);
    stopped.unwrap();
    // Well inside the time the first Board's lease would have lived.
    let handed_over = tokio::time::timeout(
        Duration::from_secs(15),
        while_running(run_schedules(&second, &who), async {
            second
                .create(BOARD, SCH, &who, spec(now_ms() + 500, None, None))
                .await
                .unwrap();
            finished(&second, &who, SCH).await
        }),
    );
    assert_eq!(handed_over.await.expect("the second Board rings alarms"), 1);
}

#[tokio::test]
async fn a_canceled_schedule_never_rings() {
    let (server, store, who) = setup().await;
    let js = server.jetstream().await;
    let schedules = Box::pin(Schedules::open(&store)).await.unwrap();
    let other = "sch_01jd0000000000000000000003";
    while_running(run_schedules(&schedules, &who), async {
        let due = now_ms() + 1500;
        schedules.create(BOARD, SCH, &who, spec(due, None, None)).await.unwrap();
        schedules.cancel(BOARD, SCH, &who).await.unwrap();
        schedules
            .create(BOARD, other, &who, spec(due + 500, None, None))
            .await
            .unwrap();
        finished(&schedules, &who, other).await;
        let due = js.get_stream("BOARD_SCHEDULE_DUE").await.unwrap();
        while due.get_info().await.unwrap().state.messages > 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let view = schedules.get(BOARD, SCH, &who).await.unwrap();
    assert_eq!(view.status, ScheduleStatus::Canceled);
    assert_eq!(view.delivered, 0);
}

#[tokio::test]
async fn an_event_reaches_its_watcher_after_a_failed_send() {
    let (server, store, who) = setup().await;
    let client = server.jetstream().await.client();
    let mut sink = client.subscribe(TARGET).await.unwrap();
    client.flush().await.unwrap();
    let watcher = Watcher {
        id: "alarms".into(),
        owner: who.owner(),
        filter: EventFilter {
            kinds: ["message.posted".into()].into(),
            ..Default::default()
        },
        target: Target::Nats(TARGET.into()),
    };
    store
        .mutate_board(BOARD, &who, BoardAction::RegisterWatcher(Box::new(watcher)))
        .await
        .unwrap();
    let watchers = Box::pin(Watchers::with_egress(
        &store,
        Egress::new(["board.watchers.targets"], []).unwrap(),
    ))
    .await
    .unwrap();
    let asked = AtomicUsize::new(0);
    // The owner's access cannot be read at first, so the first event waits for another try.
    let run = watchers.run(
        async |_: &str, _| {
            anyhow::ensure!(asked.fetch_add(1, Ordering::Relaxed) > 0, "identity is down");
            Ok(Some(who.access.clone()))
        },
        RETRY,
    );
    while_running(run, async {
        for thread in ["thr_01jd0000000000000000000011", "thr_01jd0000000000000000000012"] {
            post(&store, &who, thread).await;
            let sent = sink.next().await.unwrap();
            let event: serde_json::Value = serde_json::from_slice(&sent.payload).unwrap();
            assert_eq!(event["event"]["event"]["thread_id"], thread, "{event}");
        }
    })
    .await;
}

/// A consumer without a fixed name outlives the read it was opened for, and every one is a new name
/// on the server. The reactors only keep the ones they own.
#[tokio::test]
async fn reactors_keep_only_their_own_consumers() {
    let (server, store, who) = setup().await;
    let js = server.jetstream().await;
    let schedules = Box::pin(Schedules::open(&store)).await.unwrap();
    let watchers = Box::pin(Watchers::with_egress(
        &store,
        Egress::new(["board.watchers.targets"], []).unwrap(),
    ))
    .await
    .unwrap();
    let watcher = Watcher {
        id: "alarms".into(),
        owner: who.owner(),
        filter: EventFilter::default(),
        target: Target::Nats(TARGET.into()),
    };
    store
        .mutate_board(BOARD, &who, BoardAction::RegisterWatcher(Box::new(watcher)))
        .await
        .unwrap();
    let mut sink = js.client().subscribe(TARGET).await.unwrap();
    js.client().flush().await.unwrap();
    let run = async {
        tokio::join!(
            run_schedules(&schedules, &who),
            watchers.run(async |_: &str, _| Ok(Some(who.access.clone())), RETRY),
        );
    };
    while_running(run, async {
        for (turn, id) in [(1, SCH), (2, "sch_01jd0000000000000000000003")] {
            post(&store, &who, &format!("thr_01jd000000000000000000002{turn}")).await;
            sink.next().await.unwrap();
            schedules
                .create(BOARD, id, &who, spec(now_ms() + 500, None, None))
                .await
                .unwrap();
            finished(&schedules, &who, id).await;
        }
    })
    .await;
    keeps_only(&js, "BOARD_EVENTS", &["board_schedule_arm", "board_watchers"]).await;
    keeps_only(&js, "BOARD_REACTORS", &[]).await;
    keeps_only(&js, "BOARD_SCHEDULE_DUE", &["board_schedule_due"]).await;
    keeps_only(&js, "SCHEDULER_EVENTS", &["scheduler_execution_v1"]).await;
    keeps_only(&js, "KV_scheduler_schedules", &[]).await;
}

#[tokio::test]
async fn reads_leave_no_consumer_behind() {
    let (server, store, who) = setup().await;
    let js = server.jetstream().await;
    let schedules = Box::pin(Schedules::open(&store)).await.unwrap();
    post(&store, &who, "thr_01jd0000000000000000000021").await;
    schedules
        .create(BOARD, SCH, &who, spec(now_ms() + 3_600_000, None, None))
        .await
        .unwrap();
    let feed = Feed::new(&store);
    for _ in 0..3 {
        let events = feed
            .read(BOARD, &who.access, None, &EventFilter::default(), 10)
            .await
            .unwrap();
        assert!(!events.is_empty());
        assert_eq!(schedules.list(BOARD, &who, 10).await.unwrap().len(), 1);
    }
    keeps_only(&js, "BOARD_EVENTS", &[]).await;
}
