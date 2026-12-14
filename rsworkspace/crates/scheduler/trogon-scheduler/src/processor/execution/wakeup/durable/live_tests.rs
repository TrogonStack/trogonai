use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use async_nats::jetstream::{self, kv};
use chrono::{TimeZone, Timelike, Utc};
use futures::StreamExt;
use tokio::sync::{Barrier, Notify};
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, CommandExecution, CommandId, Event, Headers, ReadFrom,
    ReadStreamRequest, ReadStreamResponse, StreamPosition, StreamWritePrecondition,
};
use trogon_nats::test_support::RestartableTestServer;
use trogon_std::time::FixedEpochClock;
use uuid::Uuid;

use super::*;
use crate::commands::domain::{
    Delivery, MessageContent, Schedule, ScheduleEventStatus, ScheduleHeaders, ScheduleMessage,
};
use crate::commands::{CreateSchedule, PauseSchedule, ScheduleNextOccurrence};
use crate::constants::{RRULE_WAKEUP_CONSUMER, SCHEDULE_EXECUTION_STREAM};
use crate::error::SchedulerError;
use crate::processor::execution::ExecutionRuntime;
use crate::processor::execution::reconciliation::{RRuleWakeupPayload, ScheduleSubject};
use crate::processor::execution::wakeup::journal::{JetStreamWakeupJournal, WAKEUP_JOURNAL_BUCKET};
use crate::store::{EventStore, Store, connect_store};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Boundary {
    Prepared,
    BeforeSend,
    Committed,
    BeforeConfirm,
    Confirmed,
}

#[derive(Clone)]
struct Crash {
    boundary: Boundary,
    reached: Arc<Notify>,
}

impl Crash {
    async fn pause<T>(&self) -> T {
        self.reached.notify_one();
        std::future::pending().await
    }
}

struct CrashJournal {
    inner: JetStreamWakeupJournal,
    crash: Crash,
}

impl WakeupAppendJournal for CrashJournal {
    async fn load(
        &self,
        command_id: CommandId,
        schedule_id: &ScheduleId,
    ) -> Result<Option<WakeupJournalEntry>, WakeupJournalError> {
        self.inner.load(command_id, schedule_id).await
    }

    async fn prepare(&self, prepared: PreparedWakeup) -> Result<WakeupJournalEntry, WakeupJournalError> {
        let entry = self.inner.prepare(prepared).await?;
        if self.crash.boundary == Boundary::Prepared {
            return self.crash.pause().await;
        }
        Ok(entry)
    }

    async fn confirm(
        &self,
        entry: &WakeupJournalEntry,
        position: StreamPosition,
    ) -> Result<WakeupJournalEntry, WakeupJournalError> {
        if self.crash.boundary == Boundary::BeforeConfirm {
            return self.crash.pause().await;
        }
        let entry = self.inner.confirm(entry, position).await?;
        if self.crash.boundary == Boundary::Confirmed {
            return self.crash.pause().await;
        }
        Ok(entry)
    }
}

struct CrashStore {
    inner: EventStore,
    crash: Crash,
}

impl StreamRead<ScheduleId> for CrashStore {
    type Error = SchedulerError;
    async fn read_stream(&self, request: ReadStreamRequest<'_, ScheduleId>) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }
}

impl StreamAppend<ScheduleId> for CrashStore {
    type Error = SchedulerError;
    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ScheduleId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        if self.crash.boundary == Boundary::BeforeSend {
            return self.crash.pause().await;
        }
        let result = self.inner.append_stream(request).await?;
        if self.crash.boundary == Boundary::Committed {
            return self.crash.pause().await;
        }
        Ok(result)
    }
}

fn at() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 15, 18, 0, 0).unwrap()
}

fn clock(seconds: u64) -> FixedEpochClock {
    FixedEpochClock(UNIX_EPOCH + Duration::from_secs(u64::try_from(at().timestamp()).unwrap() + seconds))
}

async fn open(server: &RestartableTestServer) -> (Store, jetstream::Context, JetStreamWakeupJournal) {
    let client = async_nats::connect(server.address()).await.unwrap();
    let js = jetstream::new(client.clone());
    let store = connect_store(client).await.unwrap();
    let journal = JetStreamWakeupJournal::open(&js).await.unwrap();
    (store, js, journal)
}

async fn seed(store: &EventStore, id: &ScheduleId) {
    let create = CreateSchedule {
        catchup_window: None,
        id: id.clone(),
        status: ScheduleEventStatus::Scheduled,
        schedule: Schedule::rrule("2026-06-15T18:00:00Z", "FREQ=DAILY;COUNT=2", Some("UTC".into())).unwrap(),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: ScheduleMessage {
            content: MessageContent::json("{}"),
            headers: ScheduleHeaders::default(),
        },
    };
    CommandExecution::new(store, &create).execute().await.unwrap();
    CommandExecution::new(store, &ScheduleNextOccurrence::new(id.clone(), at()))
        .execute()
        .await
        .unwrap();
}

async fn history(store: &EventStore, id: &ScheduleId) -> ReadStreamResponse {
    store
        .read_stream(ReadStreamRequest {
            stream_id: id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn journal_application_restart_covers_send_and_settlement_boundaries() {
    let server = RestartableTestServer::start_with_jetstream().await;
    for (index, boundary) in [
        Boundary::Prepared,
        Boundary::BeforeSend,
        Boundary::Committed,
        Boundary::BeforeConfirm,
        Boundary::Confirmed,
    ]
    .into_iter()
    .enumerate()
    {
        let id = ScheduleId::from(Uuid::from_u128(100 + u128::try_from(index).unwrap()));
        let command_id = wakeup_command_id(&id, at());
        let subject = ScheduleSubject::rrule_wakeup(&id).as_str().to_owned();
        let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
        let original = {
            let (store, js, journal) = open(&server).await;
            seed(&store.event_store, &id).await;
            let crash = Crash {
                boundary,
                reached: Arc::new(Notify::new()),
            };
            let processor = DurableRRuleWakeupProcessor::with_clock(
                CrashStore {
                    inner: store.event_store.clone(),
                    crash: crash.clone(),
                },
                CrashJournal {
                    inner: journal.clone(),
                    crash: crash.clone(),
                },
                clock(7),
            );
            let task_subject = subject.clone();
            let task_payload = payload.clone();
            let task = tokio::spawn(async move { processor.process(&task_subject, &task_payload).await });
            tokio::time::timeout(Duration::from_secs(15), crash.reached.notified())
                .await
                .unwrap();
            let entry = journal.load(command_id, &id).await.unwrap().unwrap();
            if boundary == Boundary::Confirmed {
                assert!(entry.confirmed().is_some())
            } else {
                assert!(entry.confirmed().is_none())
            }
            let original = entry.prepared().clone();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            drop(journal);
            drop(js);
            drop(store);
            original
        };
        let (fresh_store, fresh_js, fresh_journal) = open(&server).await;
        let before = history(&fresh_store.event_store, &id).await;
        let recovered =
            DurableRRuleWakeupProcessor::with_clock(fresh_store.event_store.clone(), fresh_journal.clone(), clock(99))
                .process(&subject, &payload)
                .await
                .unwrap();
        let RRuleWakeupOutcome::Recorded { stream_position } = recovered else {
            panic!("recovery must identify the original occurrence")
        };
        let entry = fresh_journal.load(command_id, &id).await.unwrap().unwrap();
        assert_eq!(entry.prepared(), &original);
        assert_eq!(entry.confirmed(), Some(stream_position));
        let after = history(&fresh_store.event_store, &id).await;
        let original_events = original.request().events;
        assert_eq!(
            after
                .events
                .iter()
                .filter(|event| original_events.iter().any(|original| original.id == event.event.id))
                .map(|event| &event.event)
                .collect::<Vec<_>>(),
            original_events.iter().collect::<Vec<_>>()
        );
        if matches!(
            boundary,
            Boundary::Committed | Boundary::BeforeConfirm | Boundary::Confirmed
        ) {
            assert_eq!(after.current_position, before.current_position);
            assert_eq!(after.events, before.events);
        }
        let second = fresh_store
            .durable_wakeup_processor()
            .await
            .unwrap()
            .process(&subject, &payload)
            .await
            .unwrap();
        assert_eq!(second, recovered);
        assert_eq!(history(&fresh_store.event_store, &id).await.events, after.events);
        drop(fresh_js);
    }
}

fn proposal(command: CommandId, id: &ScheduleId, content: u8, guard: StreamWritePrecondition) -> PreparedWakeup {
    PreparedWakeup::from_request(
        command,
        &AppendStreamRequest {
            stream_id: id,
            stream_write_precondition: guard,
            events: vec![Event {
                id: command.event_id(0),
                r#type: "test.journal.v1.Recorded".into(),
                content: vec![content],
                headers: Headers::from_entries([("source", "first")]).unwrap(),
            }],
        },
    )
    .unwrap()
}

#[tokio::test]
async fn journal_real_compare_and_set_keeps_the_first_request_and_receipt() {
    let server = RestartableTestServer::start_with_jetstream().await;
    let (store, _js, journal) = open(&server).await;
    let id = ScheduleId::from(Uuid::from_u128(200));
    let command = wakeup_command_id(&id, at());
    let first = proposal(command, &id, 1, StreamWritePrecondition::NoStream);
    let changed = proposal(
        command,
        &id,
        2,
        StreamWritePrecondition::At(StreamPosition::try_new(9).unwrap()),
    );
    let (a, b) = tokio::join!(journal.prepare(first.clone()), journal.prepare(changed.clone()));
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a, b);
    assert!(a.prepared() == &first || a.prepared() == &changed);
    let entry = journal.prepare(first.clone()).await.unwrap();
    assert_eq!(entry.prepared(), a.prepared());
    let position = StreamPosition::try_new(10).unwrap();
    let (confirmed_a, confirmed_b) = tokio::join!(journal.confirm(&a, position), journal.confirm(&b, position));
    assert_eq!(confirmed_a.unwrap(), confirmed_b.unwrap());
    let final_entry = journal.load(command, &id).await.unwrap().unwrap();
    assert_eq!(final_entry.prepared(), a.prepared());
    assert_eq!(final_entry.confirmed(), Some(position));
    let recovered = DurableRRuleWakeupProcessor::with_clock(store.event_store.clone(), journal, clock(99))
        .process(
            ScheduleSubject::rrule_wakeup(&id).as_str(),
            &RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap(),
        )
        .await;
    assert!(matches!(recovered, Err(DurableWakeupError::RequiresReview(_))));
    assert!(history(&store.event_store, &id).await.events.is_empty());
}

#[tokio::test]
async fn runtime_isolates_a_superseded_wakeup_and_preserves_its_journal() {
    let server = RestartableTestServer::start_with_jetstream().await;
    let (store, js, journal) = open(&server).await;
    let id = ScheduleId::from(Uuid::from_u128(205));
    seed(&store.event_store, &id).await;
    let command_id = wakeup_command_id(&id, at());
    let subject = ScheduleSubject::rrule_wakeup(&id);
    let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
    let crash = Crash {
        boundary: Boundary::Prepared,
        reached: Arc::new(Notify::new()),
    };
    let recorder = DurableRRuleWakeupProcessor::with_clock(
        store.event_store.clone(),
        CrashJournal {
            inner: journal.clone(),
            crash: crash.clone(),
        },
        clock(7),
    );
    // Lose the prepare acknowledgement, then pause before the broker retries the wakeup.
    tokio::select! {
        result = recorder.process(subject.as_str(), &payload) => panic!("unexpected prepare result: {result:?}"),
        () = crash.reached.notified() => {}
        () = tokio::time::sleep(Duration::from_secs(10)) => panic!("prepare did not persist"),
    }
    let prepared = journal.load(command_id, &id).await.unwrap().unwrap();
    assert!(prepared.confirmed().is_none());
    CommandExecution::new(&store.event_store, &PauseSchedule::new(id.clone()))
        .execute()
        .await
        .unwrap();
    let paused = history(&store.event_store, &id).await;
    let client = async_nats::connect(server.address()).await.unwrap();
    let mut deliveries = client.subscribe("agent.run").await.unwrap();
    js.create_stream(jetstream::stream::Config {
        name: "DELIVERIES".into(),
        subjects: vec!["agent.run".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    let runtime = ExecutionRuntime::provision(client, &store).await.unwrap();
    let execution = js.get_stream(SCHEDULE_EXECUTION_STREAM).await.unwrap();
    let wakeup = js
        .publish(subject.as_str().to_owned(), payload.into())
        .await
        .unwrap()
        .await
        .unwrap();
    let verify = async {
        while execution
            .consumer_info(RRULE_WAKEUP_CONSUMER)
            .await
            .unwrap()
            .ack_floor
            .stream_sequence
            < wakeup.sequence
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(journal.load(command_id, &id).await.unwrap(), Some(prepared));
        assert_eq!(history(&store.event_store, &id).await.events, paused.events);
        let other = CreateSchedule {
            id: ScheduleId::from(Uuid::from_u128(206)),
            status: ScheduleEventStatus::Scheduled,
            schedule: Schedule::At {
                at: Utc::now().with_nanosecond(0).unwrap(),
            },
            delivery: Delivery::nats_event("agent.run").unwrap(),
            message: ScheduleMessage {
                content: MessageContent::json("{}"),
                headers: ScheduleHeaders::default(),
            },
            catchup_window: None,
        };
        CommandExecution::new(&store.event_store, &other)
            .execute()
            .await
            .unwrap();
        let delivery = deliveries.next().await.unwrap();
        assert_eq!(
            delivery.headers.unwrap().get("Trogon-Schedule-Id").unwrap().as_str(),
            other.id.to_string()
        );
    };
    tokio::select! {
        outcome = runtime.run() => panic!("review stopped the runtime: {outcome:?}"),
        result = tokio::time::timeout(Duration::from_secs(12), verify) => result.expect("settle and keep delivering"),
    }
}

#[tokio::test]
async fn journal_tombstone_is_never_recreated_as_an_absent_request() {
    let server = RestartableTestServer::start_with_jetstream().await;
    let (_store, js, journal) = open(&server).await;
    let id = ScheduleId::from(Uuid::from_u128(201));
    let command = wakeup_command_id(&id, at());
    let request = proposal(command, &id, 1, StreamWritePrecondition::NoStream);
    journal.prepare(request.clone()).await.unwrap();
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("KV-Operation", "DEL");
    js.publish_with_headers(
        format!("$KV.{WAKEUP_JOURNAL_BUCKET}.{command}"),
        headers,
        bytes::Bytes::new(),
    )
    .await
    .unwrap()
    .await
    .unwrap();
    assert!(matches!(
        journal.load(command, &id).await,
        Err(WakeupJournalError::InvalidRecord)
    ));
    assert!(matches!(
        journal.prepare(request).await,
        Err(WakeupJournalError::InvalidRecord)
    ));
    let bucket = js.get_key_value(WAKEUP_JOURNAL_BUCKET).await.unwrap();
    assert_eq!(
        bucket.entry(command.to_string()).await.unwrap().unwrap().operation,
        kv::Operation::Delete
    );
}

#[tokio::test]
async fn journal_existing_expiring_bucket_is_refused_without_mutation() {
    let server = RestartableTestServer::start_with_jetstream().await;
    let client = async_nats::connect(server.address()).await.unwrap();
    let js = jetstream::new(client);
    js.create_key_value(kv::Config {
        bucket: WAKEUP_JOURNAL_BUCKET.into(),
        max_age: Duration::from_secs(3600),
        ..Default::default()
    })
    .await
    .unwrap();
    let before = js
        .get_stream(format!("KV_{WAKEUP_JOURNAL_BUCKET}"))
        .await
        .unwrap()
        .cached_info()
        .config
        .clone();
    assert!(matches!(
        JetStreamWakeupJournal::open(&js).await,
        Err(WakeupJournalError::InvalidConfiguration)
    ));
    let after = js
        .get_stream(format!("KV_{WAKEUP_JOURNAL_BUCKET}"))
        .await
        .unwrap()
        .cached_info()
        .config
        .clone();
    assert_eq!(before, after);
}

#[tokio::test]
async fn journal_backend_read_failure_is_not_an_absent_request() {
    let server = RestartableTestServer::start_with_jetstream().await;
    let client = async_nats::connect(server.address()).await.unwrap();
    let mut js = jetstream::new(client);
    js.set_timeout(Duration::from_millis(250));
    let journal = JetStreamWakeupJournal::open(&js).await.unwrap();
    let id = ScheduleId::from(Uuid::from_u128(203));
    let command = wakeup_command_id(&id, at());
    journal
        .prepare(proposal(command, &id, 1, StreamWritePrecondition::NoStream))
        .await
        .unwrap();
    server.stop().await;
    let result = journal.load(command, &id).await;
    assert!(matches!(result, Err(WakeupJournalError::Backend(_))));
    assert!(result.unwrap_err().is_transient());
}

struct CompetingJournal {
    inner: JetStreamWakeupJournal,
    first: AtomicBool,
    barrier: Arc<Barrier>,
}

impl WakeupAppendJournal for CompetingJournal {
    async fn load(
        &self,
        command_id: CommandId,
        schedule_id: &ScheduleId,
    ) -> Result<Option<WakeupJournalEntry>, WakeupJournalError> {
        let entry = self.inner.load(command_id, schedule_id).await?;
        if self.first.swap(false, Ordering::SeqCst) {
            assert!(entry.is_none());
            self.barrier.wait().await;
        }
        Ok(entry)
    }
    async fn prepare(&self, prepared: PreparedWakeup) -> Result<WakeupJournalEntry, WakeupJournalError> {
        self.inner.prepare(prepared).await
    }
    async fn confirm(
        &self,
        entry: &WakeupJournalEntry,
        position: StreamPosition,
    ) -> Result<WakeupJournalEntry, WakeupJournalError> {
        self.inner.confirm(entry, position).await
    }
}

#[tokio::test]
async fn journal_concurrent_wakeup_processors_share_the_canonical_request() {
    let server = RestartableTestServer::start_with_jetstream().await;
    let (store, _js, journal) = open(&server).await;
    let id = ScheduleId::from(Uuid::from_u128(204));
    seed(&store.event_store, &id).await;
    let prefix = history(&store.event_store, &id).await;
    let barrier = Arc::new(Barrier::new(2));
    let first = DurableRRuleWakeupProcessor::with_clock(
        store.event_store.clone(),
        CompetingJournal {
            inner: journal.clone(),
            first: AtomicBool::new(true),
            barrier: barrier.clone(),
        },
        clock(7),
    );
    let second = DurableRRuleWakeupProcessor::with_clock(
        store.event_store.clone(),
        CompetingJournal {
            inner: journal.clone(),
            first: AtomicBool::new(true),
            barrier,
        },
        clock(99),
    );
    let subject = ScheduleSubject::rrule_wakeup(&id);
    let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
    let (one, two) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(
            first.process(subject.as_str(), &payload),
            second.process(subject.as_str(), &payload)
        )
    })
    .await
    .unwrap();
    let one = one.unwrap();
    assert_eq!(one, two.unwrap());
    let RRuleWakeupOutcome::Recorded { stream_position } = one else {
        panic!("both processors must identify the original append")
    };
    let saved = journal.load(wakeup_command_id(&id, at()), &id).await.unwrap().unwrap();
    assert_eq!(saved.confirmed(), Some(stream_position));
    let request = saved.prepared().request();
    assert_eq!(
        request.stream_write_precondition,
        StreamWritePrecondition::At(prefix.current_position.unwrap())
    );
    let after = history(&store.event_store, &id).await;
    assert_eq!(after.events.len(), prefix.events.len() + request.events.len());
    assert_eq!(
        after
            .events
            .iter()
            .skip(prefix.events.len())
            .map(|event| &event.event)
            .collect::<Vec<_>>(),
        request.events.iter().collect::<Vec<_>>()
    );
    assert_eq!(after.current_position, Some(stream_position));
}
