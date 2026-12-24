#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use futures_util::TryStreamExt;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use trogon_audit::{AuditStream, ensure_audit_stream};

use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    schedule::{ScheduleSpec, ScheduleStatus, ScheduleTarget},
    thread::{Content, Labels, ThreadAction},
    watcher::{Target, Watcher},
    watcher_dead_letter::{DeadLetterEventCase, v1},
};
use board_runtime::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed, FeedEvent},
    schedules::Schedules,
    watchers::{DeliveryOutcome, Watchers, delivery_id},
};
use futures_util::StreamExt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome};
use trogon_decider_nats::TROGON_EVENT_TYPE;

const BOARD: &str = "brd_01jd0000000000000000000000";
const THREAD: &str = "thr_01jd0000000000000000000001";
const SCH: &str = "sch_01jd0000000000000000000002";
const DLQ_STREAM: &str = "BOARD_WATCHER_DLQ";
const DLQ_SUBJECT: &str = "trogonai.board.v1.watchers.dlq.hook";
const REACTOR_STREAM: &str = "BOARD_REACTORS";
const SNAPSHOT_BUCKET: &str = "board-snapshots";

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
fn content() -> Content {
    Content {
        markdown: "Review build".into(),
        ..Default::default()
    }
}
fn post() -> ThreadAction {
    ThreadAction::Post {
        channel: "dev".into(),
        content: content(),
        labels: Default::default(),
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

#[tokio::test]
async fn schedules_preserve_actor_bound_recurrence_and_stop_on_permission_loss() {
    let (_server, store, who) = setup().await;
    let schedules = Box::pin(Schedules::open(&store)).await.unwrap();
    let past: u64 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap();
    let spec = ScheduleSpec {
        first_at_ms: past - 2000,
        every_ms: 1.try_into().ok(),
        times: 2.try_into().ok(),
        until_ms: Some(past),
        target: ScheduleTarget::Post {
            channel: "dev".parse().unwrap(),
        },
        content: content(),
        labels: Labels::new(),
    };
    schedules.create(BOARD, SCH, &who, spec.clone()).await.unwrap();
    assert!(
        schedules
            .due()
            .await
            .unwrap()
            .contains(&(BOARD.to_owned(), SCH.to_owned()))
    );
    let first = Box::pin(schedules.step(BOARD, SCH, async |_| Ok(Some(who.clone()))))
        .await
        .unwrap();
    assert_eq!(first.delivered, 1);
    assert!(matches!(first.status, ScheduleStatus::Pending { .. }));
    let restarted = Box::pin(Schedules::open(&store)).await.unwrap();
    let second = Box::pin(restarted.step(BOARD, SCH, async |_| Ok(Some(who.clone()))))
        .await
        .unwrap();
    assert_eq!(second.status, ScheduleStatus::Finished);
    assert_eq!(second.delivered, 2);
    assert!(restarted.due().await.unwrap().is_empty());
    let filter = EventFilter {
        kinds: ["message.posted".into()].into(),
        ..Default::default()
    };
    let posts = Box::pin(Feed::new(&store).read(BOARD, &who.access, None, &filter, 5))
        .await
        .unwrap();
    assert_eq!(posts.len(), 2);
    assert!(posts.iter().all(|event| event.actor.as_deref() == Some("ada+ops")));
    let revoked = "sch_01jd0000000000000000000003";
    restarted.create(BOARD, revoked, &who, spec).await.unwrap();
    let mut denied = who.clone();
    denied.access.role_cap.remove(&Permission::Post);
    assert_eq!(
        Box::pin(restarted.step(BOARD, revoked, async |_| Ok(Some(denied.clone()))))
            .await
            .unwrap()
            .status,
        ScheduleStatus::AccessRevoked
    );
}

#[tokio::test]
async fn watcher_delivers_to_nats_and_suppresses_its_authenticated_callback() {
    let (server, store, who) = setup().await;
    let js = server.jetstream().await;
    let mut sink = js
        .client()
        .subscribe("board.watchers.targets.notifications")
        .await
        .unwrap();
    let watchers = Watchers::open(&store).await.unwrap();
    let watcher = Watcher {
        id: "notifications".into(),
        owner: who.owner(),
        filter: EventFilter {
            kinds: ["message.posted".into()].into(),
            ..Default::default()
        },
        target: Target::Nats("board.watchers.targets.notifications".into()),
    };
    store
        .mutate_board(BOARD, &who, BoardAction::RegisterWatcher(Box::new(watcher)))
        .await
        .unwrap();
    store.write_message(BOARD, &who, THREAD, None, post()).await.unwrap();
    let checks = std::sync::atomic::AtomicUsize::new(0);
    let interrupted = watchers.step(
        BOARD,
        "notifications",
        async |_| Ok((checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0).then(|| who.access.clone())),
        1,
        Duration::ZERO,
    );
    assert_eq!(Box::pin(interrupted).await.unwrap(), DeliveryOutcome::Idle);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), sink.next())
            .await
            .is_err()
    );
    let step = watchers.step(
        BOARD,
        "notifications",
        async |_| Ok(Some(who.access.clone())),
        1,
        Duration::ZERO,
    );
    assert_eq!(Box::pin(step).await.unwrap(), DeliveryOutcome::Delivered);
    let received = tokio::time::timeout(Duration::from_secs(2), sink.next())
        .await
        .unwrap()
        .unwrap();
    let event: FeedEvent = serde_json::from_slice(&received.payload).unwrap();
    let headers = received.headers.unwrap();
    let id = delivery_id(BOARD, "notifications", &event.cursor).unwrap();
    assert_eq!(headers.get("Nats-Msg-Id").unwrap().as_str(), id);
    assert_eq!(headers.get("Idempotency-Key").unwrap().as_str(), id);
    assert_eq!(headers.get("Board-Watcher").unwrap().as_str(), "notifications");
    store
        .write_watcher_message(
            BOARD,
            &who,
            "notifications",
            "thr_01jd0000000000000000000002",
            Some(event.cursor.0),
            post(),
        )
        .await
        .unwrap();
    assert_eq!(
        Box::pin(watchers.step(
            BOARD,
            "notifications",
            async |_| Ok(Some(who.access.clone())),
            1,
            Duration::ZERO
        ))
        .await
        .unwrap(),
        DeliveryOutcome::Skipped
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), sink.next())
            .await
            .is_err()
    );
}

async fn consumer_count(server: &common::Server, stream: &str) -> usize {
    let js = server.jetstream().await;
    js.get_stream(stream).await.unwrap().cached_info().state.consumer_count
}

/// Every consumer a tick opens is ephemeral and outlives it, so a tick that finds nothing new must
/// not open one.
#[tokio::test]
async fn idle_ticks_open_no_consumers() {
    let (server, store, who) = setup().await;
    let schedules = Box::pin(Schedules::open(&store)).await.unwrap();
    let watchers = Watchers::open(&store).await.unwrap();
    let hour_from_now: u64 = (SystemTime::now() + Duration::from_secs(3600))
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap();
    let spec = ScheduleSpec {
        first_at_ms: hour_from_now,
        every_ms: None,
        times: None,
        until_ms: None,
        target: ScheduleTarget::Post {
            channel: "dev".parse().unwrap(),
        },
        content: content(),
        labels: Labels::new(),
    };
    schedules.create(BOARD, SCH, &who, spec).await.unwrap();
    let watcher = Watcher {
        id: "notifications".into(),
        owner: who.owner(),
        filter: EventFilter::default(),
        target: Target::Nats("board.watchers.targets.notifications".into()),
    };
    store
        .mutate_board(BOARD, &who, BoardAction::RegisterWatcher(Box::new(watcher)))
        .await
        .unwrap();
    // An event the watcher never sees moves the stream past its cursor for good.
    store
        .mutate_board(
            "brd_01jd0000000000000000000009",
            &who,
            BoardAction::Create {
                name: "Elsewhere".into(),
            },
        )
        .await
        .unwrap();
    let tick = async || {
        assert!(schedules.due().await.unwrap().is_empty());
        assert_eq!(
            watchers.active().await.unwrap(),
            [(BOARD.to_owned(), "notifications".to_owned())]
        );
        let step = watchers.step(
            BOARD,
            "notifications",
            async |_| Ok(Some(who.access.clone())),
            1,
            Duration::ZERO,
        );
        assert_eq!(Box::pin(step).await.unwrap(), DeliveryOutcome::Idle);
    };
    tick().await;
    let events = consumer_count(&server, "BOARD_EVENTS").await;
    let timers = consumer_count(&server, "KV_scheduler_schedules").await;
    for _ in 0..3 {
        tick().await;
    }
    assert_eq!(consumer_count(&server, "BOARD_EVENTS").await, events);
    assert_eq!(consumer_count(&server, "KV_scheduler_schedules").await, timers);
}

/// Registers watcher "hook" against a refused loopback port and posts one message for it.
async fn refused_hook(store: &Store, who: &Caller) -> board_runtime::watchers::Egress {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    // A closed loopback port deterministically refuses the test delivery.
    drop(listener);
    let watcher = Watcher {
        id: "hook".into(),
        owner: who.owner(),
        filter: EventFilter {
            kinds: ["message.posted".into()].into(),
            ..Default::default()
        },
        target: Target::Http(format!("http://{address}/watch").parse().unwrap()),
    };
    store
        .mutate_board(BOARD, who, BoardAction::RegisterWatcher(Box::new(watcher)))
        .await
        .unwrap();
    store.write_message(BOARD, who, THREAD, None, post()).await.unwrap();
    let origin = format!("http://{address}");
    board_runtime::watchers::Egress::new(["board.watchers.targets"], [origin.as_str()]).unwrap()
}

async fn step_hook(watchers: &Watchers, who: &Caller, retry_limit: u32) -> DeliveryOutcome {
    Box::pin(watchers.step(
        BOARD,
        "hook",
        async |_| Ok(Some(who.access.clone())),
        retry_limit,
        Duration::ZERO,
    ))
    .await
    .unwrap()
}

async fn dead_letter_count(server: &common::Server) -> u64 {
    let mut dlq = server.jetstream().await.get_stream(DLQ_STREAM).await.unwrap();
    dlq.info().await.unwrap().state.messages
}

async fn last_dead_letter(server: &common::Server) -> v1::DeliveryDeadLettered {
    let dlq = server.jetstream().await.get_stream(DLQ_STREAM).await.unwrap();
    let record = dlq.get_last_raw_message_by_subject(DLQ_SUBJECT).await.unwrap();
    let event_type = record.headers.get(TROGON_EVENT_TYPE).unwrap().as_str().to_owned();
    match v1::DeadLetterEvent::decode(EventData::new(&event_type, &record.payload)).unwrap() {
        EventDecodeOutcome::Decoded(v1::DeadLetterEvent {
            event: Some(DeadLetterEventCase::DeliveryDeadLettered(event)),
            ..
        }) => *event,
        other => panic!("unexpected dead letter record: {other:?}"),
    }
}

/// Drops every reactor lane, as if the delivery cursors were lost.
async fn lose_delivery_cursors(js: &async_nats::jetstream::Context) {
    js.get_stream(REACTOR_STREAM).await.unwrap().purge().await.unwrap();
    let snapshots = js.get_key_value(SNAPSHOT_BUCKET).await.unwrap();
    let keys: Vec<String> = snapshots.keys().await.unwrap().try_collect().await.unwrap();
    for key in keys.into_iter().filter(|key| key.starts_with("read.v1.reactors.")) {
        snapshots.purge(key).await.unwrap();
    }
}

#[tokio::test]
async fn failed_webhook_persists_retry_and_dead_letters_after_restart() {
    let (server, store, who) = setup().await;
    let policy = refused_hook(&store, &who).await;
    let first = Watchers::with_egress(&store, policy.clone()).await.unwrap();
    assert_eq!(step_hook(&first, &who, 1).await, DeliveryOutcome::Retry);
    let resumed = Watchers::with_egress(&store, policy).await.unwrap();
    assert_eq!(step_hook(&resumed, &who, 1).await, DeliveryOutcome::DeadLettered);
    let failure = last_dead_letter(&server).await;
    assert_eq!(failure.attempts, 2);
    assert_eq!(failure.board, BOARD);
    assert_eq!(failure.watcher, "hook");
    assert!(!failure.cursor.is_empty());
    assert!(failure.delivery_id.ends_with(&failure.cursor));
    assert_eq!(dead_letter_count(&server).await, 1);
}

#[tokio::test]
async fn concurrent_steps_dead_letter_a_delivery_once() {
    let (server, store, who) = setup().await;
    let policy = refused_hook(&store, &who).await;
    let workers = futures_util::future::join_all((0..8).map(|_| Watchers::with_egress(&store, policy.clone())))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let outcomes = futures_util::future::join_all(workers.iter().map(|w| step_hook(w, &who, 0))).await;
    // One worker holds the delivery; the others find it held or already dead-lettered.
    assert!(outcomes.contains(&DeliveryOutcome::DeadLettered), "{outcomes:?}");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, DeliveryOutcome::DeadLettered | DeliveryOutcome::Idle)),
        "{outcomes:?}"
    );
    assert_eq!(dead_letter_count(&server).await, 1);
}

#[tokio::test]
async fn dead_letters_stay_unique_after_the_delivery_cursor_is_lost() {
    let (server, store, who) = setup().await;
    let policy = refused_hook(&store, &who).await;
    let watchers = Watchers::with_egress(&store, policy).await.unwrap();
    assert_eq!(step_hook(&watchers, &who, 0).await, DeliveryOutcome::DeadLettered);
    lose_delivery_cursors(&server.jetstream().await).await;
    assert_eq!(step_hook(&watchers, &who, 0).await, DeliveryOutcome::DeadLettered);
    assert_eq!(dead_letter_count(&server).await, 1);
}

#[tokio::test]
async fn dead_letters_stay_unique_beyond_the_duplicate_window() {
    let (server, store, who) = setup().await;
    let js = server.jetstream().await;
    js.create_stream(async_nats::jetstream::stream::Config {
        name: DLQ_STREAM.into(),
        subjects: vec!["trogonai.board.v1.watchers.dlq.*".into()],
        duplicate_window: Duration::from_millis(100),
        ..Default::default()
    })
    .await
    .unwrap();
    let policy = refused_hook(&store, &who).await;
    let watchers = Watchers::with_egress(&store, policy).await.unwrap();
    assert_eq!(step_hook(&watchers, &who, 0).await, DeliveryOutcome::DeadLettered);
    lose_delivery_cursors(&js).await;
    // Message id deduplication no longer covers the first record.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(step_hook(&watchers, &who, 0).await, DeliveryOutcome::DeadLettered);
    assert_eq!(dead_letter_count(&server).await, 1);
}

#[tokio::test]
async fn trusted_http_origin_receives_the_delivery_id_of_the_event() {
    let (_server, store, who) = setup().await;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let sink = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut head = String::new();
        let mut key = None;
        let mut bytes = 0;
        loop {
            head.clear();
            assert!(stream.read_line(&mut head).await.unwrap() > 0);
            if head == "\r\n" {
                break;
            }
            if let Some((name, value)) = head.split_once(':') {
                match name.to_ascii_lowercase().as_str() {
                    "idempotency-key" => key = Some(value.trim().to_owned()),
                    "content-length" => bytes = value.trim().parse().unwrap(),
                    _ => {}
                }
            }
        }
        let mut body = vec![0; bytes];
        stream.read_exact(&mut body).await.unwrap();
        let event: FeedEvent = serde_json::from_slice(&body).unwrap();
        stream
            .get_mut()
            .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let id = delivery_id(BOARD, "http", &event.cursor).unwrap();
        assert_eq!(key.as_deref(), Some(id.as_str()));
        event
    });
    let target = Target::Http(format!("{origin}/callback").parse().unwrap());
    let watcher = Watcher {
        id: "http".into(),
        owner: who.owner(),
        filter: EventFilter {
            kinds: ["message.posted".into()].into(),
            ..Default::default()
        },
        target,
    };
    store
        .mutate_board(BOARD, &who, BoardAction::RegisterWatcher(Box::new(watcher)))
        .await
        .unwrap();
    store.write_message(BOARD, &who, THREAD, None, post()).await.unwrap();
    let policy = board_runtime::watchers::Egress::new(["board.watchers.targets"], [origin.as_str()]).unwrap();
    let watchers = Watchers::with_egress(&store, policy).await.unwrap();
    assert_eq!(
        Box::pin(watchers.step(BOARD, "http", async |_| Ok(Some(who.access.clone())), 1, Duration::ZERO))
            .await
            .unwrap(),
        DeliveryOutcome::Delivered
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), sink)
            .await
            .unwrap()
            .unwrap()
            .actor,
        Some(who.actor())
    );
}

#[tokio::test]
async fn watcher_resumes_filtered_backlog_beyond_a_scan_batch() {
    let (server, store, who) = setup().await;
    store
        .mutate_board(
            BOARD,
            &who,
            BoardAction::CreateChannel {
                path: "dev".parse().unwrap(),
            },
        )
        .await
        .unwrap();
    let js = server.jetstream().await;
    let subject = "board.watchers.targets.backlog";
    let mut sink = js.client().subscribe(subject).await.unwrap();
    let watcher = Watcher {
        id: "backlog".into(),
        owner: who.owner(),
        filter: EventFilter {
            text: Some("final match".to_owned()),
            ..Default::default()
        },
        target: Target::Nats(subject.into()),
    };
    store
        .mutate_board(BOARD, &who, BoardAction::RegisterWatcher(Box::new(watcher)))
        .await
        .unwrap();
    futures_util::stream::iter(1u128..=134)
        .map(|n| {
            let (store, who) = (&store, &who);
            async move {
                let thread = format!("thr_{}", ulid::Ulid::from(n).to_string().to_lowercase());
                Box::pin(store.write_message(BOARD, who, &thread, None, post()))
                    .await
                    .map(|_| ())
            }
        })
        .buffer_unordered(8)
        .try_collect::<Vec<()>>()
        .await
        .unwrap();
    let action = ThreadAction::Post {
        channel: "dev".into(),
        content: Content {
            markdown: "final match".into(),
            ..Default::default()
        },
        labels: Default::default(),
    };
    store.write_message(BOARD, &who, THREAD, None, action).await.unwrap();
    let first = Watchers::open(&store).await.unwrap();
    assert_eq!(
        Box::pin(first.step(
            BOARD,
            "backlog",
            async |_| Ok(Some(who.access.clone())),
            1,
            Duration::ZERO
        ))
        .await
        .unwrap(),
        DeliveryOutcome::Skipped
    );
    drop(first);
    let restarted = Watchers::open(&store).await.unwrap();
    assert_eq!(
        Box::pin(restarted.step(
            BOARD,
            "backlog",
            async |_| Ok(Some(who.access.clone())),
            1,
            Duration::ZERO
        ))
        .await
        .unwrap(),
        DeliveryOutcome::Delivered
    );
    let message = tokio::time::timeout(Duration::from_secs(2), sink.next())
        .await
        .unwrap()
        .unwrap();
    let delivered: FeedEvent = serde_json::from_slice(&message.payload).unwrap();
    let filter = EventFilter {
        kinds: ["message.posted".into()].into(),
        ..Default::default()
    };
    let feed = Feed::new(&store);
    let mut after = None;
    let mut cursors = std::collections::HashSet::new();
    for expected in [37, 37, 37, 24, 0] {
        let page = Box::pin(feed.read(BOARD, &who.access, after.as_ref(), &filter, 37))
            .await
            .unwrap();
        assert_eq!(page.len(), expected);
        for item in page {
            assert!(cursors.insert(item.cursor.0.clone()));
            after = Some(item.cursor);
        }
    }
    assert_eq!(cursors.len(), 135);
    assert_eq!(after.unwrap(), delivered.cursor);
    assert_eq!(
        Box::pin(restarted.step(
            BOARD,
            "backlog",
            async |_| Ok(Some(who.access.clone())),
            1,
            Duration::ZERO
        ))
        .await
        .unwrap(),
        DeliveryOutcome::Idle
    );
}

#[tokio::test]
async fn platform_audit_gates_permits_and_records_refusals() {
    let (server, store, who) = setup().await;
    let js = server.jetstream().await;
    let subject = "board.watchers.targets.audit";
    let mut sink = js.client().subscribe(subject).await.unwrap();
    for (id, destination) in [("permitted", subject), ("refused", "outside.output")] {
        let watcher = Watcher {
            id: id.into(),
            owner: who.owner(),
            filter: EventFilter {
                kinds: ["message.posted".into()].into(),
                ..Default::default()
            },
            target: Target::Nats(destination.into()),
        };
        store
            .mutate_board(BOARD, &who, BoardAction::RegisterWatcher(Box::new(watcher)))
            .await
            .unwrap();
    }
    let watchers = Watchers::open(&store)
        .await
        .unwrap()
        .with_platform_audit("tenant", "demo")
        .unwrap();
    store.write_message(BOARD, &who, THREAD, None, post()).await.unwrap();
    assert_eq!(
        Box::pin(watchers.step(
            BOARD,
            "permitted",
            async |_| Ok(Some(who.access.clone())),
            3,
            Duration::ZERO
        ))
        .await
        .unwrap(),
        DeliveryOutcome::Retry
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), sink.next())
            .await
            .is_err()
    );
    let audit = ensure_audit_stream(&js, AuditStream::Audit, 1.try_into().unwrap())
        .await
        .unwrap();
    watchers.drain_audit().await;
    assert_eq!(
        Box::pin(watchers.step(
            BOARD,
            "permitted",
            async |_| Ok(Some(who.access.clone())),
            3,
            Duration::ZERO
        ))
        .await
        .unwrap(),
        DeliveryOutcome::Delivered
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(2), sink.next())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        Box::pin(watchers.step(
            BOARD,
            "refused",
            async |_| Ok(Some(who.access.clone())),
            3,
            Duration::ZERO
        ))
        .await
        .unwrap(),
        DeliveryOutcome::Retry
    );
    for terminal in ["allow", "deny"] {
        let record = audit
            .get_last_raw_message_by_subject(&format!("platform.v1.audit.decision.demo.{terminal}"))
            .await
            .unwrap();
        let encoded = String::from_utf8_lossy(&record.payload);
        assert!(encoded.contains("watcher.nats"));
        for private in [subject, "outside.output", "Review build", THREAD] {
            assert!(!encoded.contains(private));
        }
    }
}

#[tokio::test]
async fn scheduled_reply_resolves_a_readable_message_to_its_thread() {
    let (_server, store, who) = setup().await;
    let message = "msg_01jd0000000000000000000010";
    store.write_message(BOARD, &who, THREAD, None, post()).await.unwrap();
    store
        .write_message(
            BOARD,
            &who,
            THREAD,
            None,
            ThreadAction::Reply {
                no_sync: None,
                reply_to: None,
                id: message.into(),
                after: None,
                content: content(),
                labels: Default::default(),
            },
        )
        .await
        .unwrap();
    let schedules = Box::pin(Schedules::open(&store)).await.unwrap();
    let spec = ScheduleSpec {
        first_at_ms: 1,
        every_ms: None,
        times: None,
        until_ms: None,
        target: ScheduleTarget::Reply { thread: message.into() },
        content: content(),
        labels: Default::default(),
    };
    let view = Box::pin(schedules.create(BOARD, SCH, &who, spec)).await.unwrap();
    assert_eq!(view.spec.target, ScheduleTarget::Reply { thread: THREAD.into() });
    let result = Box::pin(schedules.step(BOARD, SCH, async |_| Ok(Some(who.clone()))))
        .await
        .unwrap();
    assert_eq!(result.status, ScheduleStatus::Finished);
    let filter = EventFilter {
        thread: Some(message.into()),
        ..Default::default()
    };
    let events = Box::pin(Feed::new(&store).read(BOARD, &who.access, None, &filter, 10))
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    let state = store.read_thread(BOARD, &who, THREAD).await.unwrap();
    assert_eq!(state.message_order.len(), 3);
    assert_eq!(
        state.message(state.message_order.last().unwrap()).unwrap().author,
        who.actor()
    );
}
