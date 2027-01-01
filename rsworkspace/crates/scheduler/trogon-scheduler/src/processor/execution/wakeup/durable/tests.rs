use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, TimeZone, Utc};
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, DeciderRuntime, InMemoryStore, Native, ReadFrom, ReadStreamRequest,
    ReadStreamResponse, StreamAppendError, StreamPosition,
};
use trogon_std::time::FixedEpochClock;
use uuid::Uuid;

use super::*;
use crate::commands::domain::{
    Delivery, MessageContent, Schedule, ScheduleEventStatus, ScheduleHeaders, ScheduleMessage,
};
use crate::commands::{CreateSchedule, PauseSchedule, ScheduleNextOccurrence};
use crate::processor::execution::reconciliation::{RRuleWakeupPayload, ScheduleSubject};
use crate::processor::execution::wakeup::journal::{PreparedWakeup, WakeupJournalEntry, WakeupJournalError};
use trogon_decider_runtime::CommandId;

#[derive(Clone, Default)]
struct MemoryJournal(Arc<Mutex<Option<WakeupJournalEntry>>>);

#[derive(Clone, Default)]
struct MemoryStore(InMemoryStore);

impl StreamRead<ScheduleId> for MemoryStore {
    type Error = std::convert::Infallible;
    async fn read_stream(&self, request: ReadStreamRequest<'_, ScheduleId>) -> Result<ReadStreamResponse, Self::Error> {
        self.0
            .read_stream(ReadStreamRequest {
                stream_id: request.stream_id.to_string().as_str(),
                from: request.from,
            })
            .await
    }
}

impl StreamAppend<ScheduleId> for MemoryStore {
    type Error = StreamAppendError;
    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ScheduleId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.0
            .append_stream(AppendStreamRequest {
                stream_id: request.stream_id.to_string().as_str(),
                stream_write_precondition: request.stream_write_precondition,
                events: request.events,
            })
            .await
    }
}

impl WakeupAppendJournal for MemoryJournal {
    async fn load(&self, _: CommandId, _: &ScheduleId) -> Result<Option<WakeupJournalEntry>, WakeupJournalError> {
        Ok(self.0.lock().unwrap().clone())
    }

    async fn prepare(&self, prepared: PreparedWakeup) -> Result<WakeupJournalEntry, WakeupJournalError> {
        let mut state = self.0.lock().unwrap();
        Ok(state.get_or_insert(WakeupJournalEntry::new(prepared, 1, None)?).clone())
    }

    async fn confirm(
        &self,
        entry: &WakeupJournalEntry,
        position: StreamPosition,
    ) -> Result<WakeupJournalEntry, WakeupJournalError> {
        let mut state = self.0.lock().unwrap();
        let confirmed = WakeupJournalEntry::new(entry.prepared().clone(), 2, Some(position))?;
        *state = Some(confirmed.clone());
        Ok(confirmed)
    }
}

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 15, 18, 0, 0).unwrap()
}

fn clock(seconds: u64) -> FixedEpochClock {
    FixedEpochClock(UNIX_EPOCH + Duration::from_secs(u64::try_from(at().timestamp()).unwrap() + seconds))
}

async fn seed() -> (MemoryStore, ScheduleId) {
    let store = MemoryStore::default();
    let id = ScheduleId::from(Uuid::from_u128(17));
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
    let runtime = DeciderRuntime::new(&store, Native);
    runtime.execute(&create).await.unwrap();
    runtime
        .execute(&ScheduleNextOccurrence::new(id.clone(), at()))
        .await
        .unwrap();
    (store, id)
}

#[tokio::test]
async fn journal_wakeup_persists_original_before_reporting_committed() {
    let (store, id) = seed().await;
    let journal = MemoryJournal::default();
    let subject = ScheduleSubject::rrule_wakeup(&id);
    let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
    let result = DurableRRuleWakeupProcessor::with_clock(store, journal.clone(), clock(7))
        .process(subject.as_str(), &payload)
        .await
        .unwrap();
    let RRuleWakeupOutcome::Recorded { stream_position } = result else {
        panic!("expected recorded occurrence")
    };
    let saved = journal
        .0
        .lock()
        .unwrap()
        .clone()
        .expect("the original append must survive the worker");
    assert_eq!(saved.prepared().request().stream_id, &id);
    assert_eq!(saved.confirmed(), Some(stream_position));
}

#[tokio::test]
async fn journal_confirmed_receipt_never_creates_missing_evidence() {
    let (original_store, id) = seed().await;
    let journal = MemoryJournal::default();
    let subject = ScheduleSubject::rrule_wakeup(&id);
    let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
    DurableRRuleWakeupProcessor::with_clock(original_store, journal.clone(), clock(7))
        .process(subject.as_str(), &payload)
        .await
        .unwrap();
    let (restored_store, _) = seed().await;
    let before = restored_store
        .read_stream(ReadStreamRequest {
            stream_id: &id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    let result = DurableRRuleWakeupProcessor::with_clock(restored_store.clone(), journal, clock(99))
        .process(subject.as_str(), &payload)
        .await;
    assert!(matches!(result, Err(DurableWakeupError::RequiresReview(_))));
    let after = restored_store
        .read_stream(ReadStreamRequest {
            stream_id: &id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    assert_eq!(after.current_position, before.current_position);
    assert_eq!(
        after.events.iter().map(|event| &event.event).collect::<Vec<_>>(),
        before.events.iter().map(|event| &event.event).collect::<Vec<_>>()
    );
}

#[derive(Clone, Copy)]
enum FailedOperation {
    Load,
    Prepare,
    Confirm,
}

#[derive(Clone)]
struct FaultJournal {
    inner: MemoryJournal,
    operation: FailedOperation,
    persisted: bool,
}

fn unavailable() -> WakeupJournalError {
    WakeupJournalError::Backend(Box::new(std::io::Error::from(std::io::ErrorKind::TimedOut)))
}

impl WakeupAppendJournal for FaultJournal {
    async fn load(
        &self,
        command: CommandId,
        schedule_id: &ScheduleId,
    ) -> Result<Option<WakeupJournalEntry>, WakeupJournalError> {
        if matches!(self.operation, FailedOperation::Load) {
            return Err(unavailable());
        }
        self.inner.load(command, schedule_id).await
    }
    async fn prepare(&self, prepared: PreparedWakeup) -> Result<WakeupJournalEntry, WakeupJournalError> {
        if matches!(self.operation, FailedOperation::Prepare) {
            if self.persisted {
                self.inner.prepare(prepared).await?;
            }
            return Err(unavailable());
        }
        self.inner.prepare(prepared).await
    }
    async fn confirm(
        &self,
        entry: &WakeupJournalEntry,
        position: StreamPosition,
    ) -> Result<WakeupJournalEntry, WakeupJournalError> {
        if matches!(self.operation, FailedOperation::Confirm) {
            if self.persisted {
                self.inner.confirm(entry, position).await?;
            }
            return Err(unavailable());
        }
        self.inner.confirm(entry, position).await
    }
}

#[derive(Clone)]
struct UnavailableClock;

impl EpochClock for UnavailableClock {
    fn system_time(&self) -> SystemTime {
        panic!("recovery must not read the clock")
    }
}

async fn retained(store: &MemoryStore, id: &ScheduleId) -> ReadStreamResponse {
    store
        .read_stream(ReadStreamRequest {
            stream_id: id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap()
}

fn assert_unavailable(result: &Result<RRuleWakeupOutcome, DurableWakeupError>) {
    let Err(DurableWakeupError::Journal(WakeupJournalError::Backend(source))) = result else {
        panic!("expected unavailable journal")
    };
    assert_eq!(
        source.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::TimedOut
    );
    assert!(result.as_ref().unwrap_err().is_transient());
}

#[tokio::test]
async fn journal_failed_prepare_never_appends() {
    for persisted in [false, true] {
        let (store, id) = seed().await;
        let journal = MemoryJournal::default();
        let before = retained(&store, &id).await;
        let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
        let subject = ScheduleSubject::rrule_wakeup(&id);
        let result = DurableRRuleWakeupProcessor::with_clock(
            store.clone(),
            FaultJournal {
                inner: journal.clone(),
                operation: FailedOperation::Prepare,
                persisted,
            },
            clock(7),
        )
        .process(subject.as_str(), &payload)
        .await;
        assert_unavailable(&result);
        let after = retained(&store, &id).await;
        assert_eq!(after.current_position, before.current_position);
        assert_eq!(
            after.events.iter().map(|event| &event.event).collect::<Vec<_>>(),
            before.events.iter().map(|event| &event.event).collect::<Vec<_>>()
        );
        assert_eq!(journal.0.lock().unwrap().is_some(), persisted);
        let resumed = DurableRRuleWakeupProcessor::with_clock(store.clone(), journal.clone(), clock(99))
            .process(subject.as_str(), &payload)
            .await
            .unwrap();
        assert!(matches!(resumed, RRuleWakeupOutcome::Recorded { .. }));
    }
}

#[tokio::test]
async fn journal_failed_settlement_never_reports_success() {
    for persisted in [false, true] {
        let (store, id) = seed().await;
        let journal = MemoryJournal::default();
        let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
        let subject = ScheduleSubject::rrule_wakeup(&id);
        let result = DurableRRuleWakeupProcessor::with_clock(
            store.clone(),
            FaultJournal {
                inner: journal.clone(),
                operation: FailedOperation::Confirm,
                persisted,
            },
            clock(7),
        )
        .process(subject.as_str(), &payload)
        .await;
        assert_unavailable(&result);
        assert_eq!(
            journal.0.lock().unwrap().as_ref().unwrap().confirmed().is_some(),
            persisted
        );
        let before = retained(&store, &id).await;
        let resumed = DurableRRuleWakeupProcessor::with_clock(store.clone(), journal, UnavailableClock)
            .process(subject.as_str(), &payload)
            .await
            .unwrap();
        assert!(matches!(resumed, RRuleWakeupOutcome::Recorded { .. }));
        assert_eq!(retained(&store, &id).await.current_position, before.current_position);
    }
}

#[tokio::test]
async fn journal_load_failure_never_redecides_or_reads_the_clock() {
    let (store, id) = seed().await;
    let before = retained(&store, &id).await;
    let result = DurableRRuleWakeupProcessor::with_clock(
        store.clone(),
        FaultJournal {
            inner: MemoryJournal::default(),
            operation: FailedOperation::Load,
            persisted: false,
        },
        UnavailableClock,
    )
    .process(
        ScheduleSubject::rrule_wakeup(&id).as_str(),
        &RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap(),
    )
    .await;
    assert_unavailable(&result);
    assert_eq!(retained(&store, &id).await.current_position, before.current_position);
}

#[tokio::test]
async fn journal_confirmed_original_is_found_before_later_writes_without_a_clock() {
    let (store, id) = seed().await;
    let journal = MemoryJournal::default();
    let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
    let subject = ScheduleSubject::rrule_wakeup(&id);
    let original = DurableRRuleWakeupProcessor::with_clock(store.clone(), journal.clone(), clock(7))
        .process(subject.as_str(), &payload)
        .await
        .unwrap();
    DeciderRuntime::new(&store, Native)
        .execute(&PauseSchedule::new(id.clone()))
        .await
        .unwrap();
    let before = retained(&store, &id).await;
    let resumed = DurableRRuleWakeupProcessor::with_clock(store.clone(), journal, UnavailableClock)
        .process(subject.as_str(), &payload)
        .await
        .unwrap();
    assert_eq!(resumed, original);
    assert_eq!(retained(&store, &id).await.current_position, before.current_position);
}

#[tokio::test]
async fn journal_superseded_original_requires_review_without_redeciding() {
    let (store, id) = seed().await;
    let journal = MemoryJournal::default();
    let payload = RRuleWakeupPayload::new(id.clone(), at()).encode().unwrap();
    let subject = ScheduleSubject::rrule_wakeup(&id);
    let result = DurableRRuleWakeupProcessor::with_clock(
        store.clone(),
        FaultJournal {
            inner: journal.clone(),
            operation: FailedOperation::Prepare,
            persisted: true,
        },
        clock(7),
    )
    .process(subject.as_str(), &payload)
    .await;
    assert_unavailable(&result);
    let original = journal.0.lock().unwrap().clone().unwrap();
    DeciderRuntime::new(&store, Native)
        .execute(&PauseSchedule::new(id.clone()))
        .await
        .unwrap();
    let before = retained(&store, &id).await;
    let result = DurableRRuleWakeupProcessor::with_clock(store.clone(), journal.clone(), UnavailableClock)
        .process(subject.as_str(), &payload)
        .await;
    assert!(matches!(&result, Err(DurableWakeupError::RequiresReview(_))));
    assert!(!result.unwrap_err().is_transient());
    assert_eq!(journal.0.lock().unwrap().as_ref(), Some(&original));
    assert_eq!(retained(&store, &id).await.current_position, before.current_position);
}
