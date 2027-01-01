use std::time::Duration;

use buffa::MessageField;
use chrono::{DateTime, Utc};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use trogon_decider_runtime::{HeaderName, Headers, StreamPosition};
use trogonai_scheduler_proto::v1;

use super::super::testkit::{
    InMemoryExecution, InMemoryKv, MemoryEventStore, command_id, foreign_stream_event, malformed_stream_event,
    recorded_at, schedule_id, stream_event, stream_event_with_headers,
};
use super::*;
use crate::commands::domain::{
    CatchupWindow, Delivery, MessageContent, MessageEnvelope, Schedule, ScheduleEventDelivery, ScheduleEventSchedule,
    ScheduleEventStatus, ScheduleHeaders, ScheduleMessage, ScheduleOccurrenceSequence,
};
use crate::processor::execution::checkpoints::{ReconcileOutcome, ScheduleCheckpointStore, ScheduleStatus};
use crate::processor::execution::execution_schedules::ExecutionScheduleWriter;
use crate::processor::execution::reconciliation::ScheduleSubject;

type Processor = ScheduleProcessor<InMemoryExecution, InMemoryExecution, InMemoryKv, MemoryEventStore>;

struct Harness {
    processor: Processor,
    kv: InMemoryKv,
    execution: InMemoryExecution,
    event_store: MemoryEventStore,
}

impl Harness {
    fn new() -> Self {
        let kv = InMemoryKv::new();
        let execution = InMemoryExecution::new();
        let event_store = MemoryEventStore::default();
        let writer = ExecutionScheduleWriter::new(execution.clone(), execution.clone());
        let processor = ScheduleProcessor::new(
            writer,
            ScheduleCheckpointStore::new(kv.clone()),
            event_store.clone(),
            "SCHEDULER_SCHEDULE_EVENTS",
            Arc::new(ProcessorMetrics::new()),
        );
        Self {
            processor,
            kv,
            execution,
            event_store,
        }
    }

    fn subject(&self, id: &str) -> ScheduleSubject {
        ScheduleSubject::execution(&key_for_stream(id))
    }

    fn checkpoint_key(&self, id: &str) -> String {
        format!("v1.{}", key_for_stream(id).storage_key())
    }

    async fn process(&self, event: &v1::ScheduleEvent, id: &str, position: u64) -> Processed {
        self.process_stream(&stream_event(event, id, position)).await
    }

    async fn process_stream(&self, event: &StreamEvent) -> Processed {
        self.seed_creation(event);
        self.processor
            .process(event, recorded_at())
            .await
            .expect("durable outcome")
    }

    /// Hand-built creations are also stored so the processor can arm the
    /// schedule's first occurrence against its aggregate.
    fn seed_creation(&self, event: &StreamEvent) {
        if event.event.r#type == "trogonai.scheduler.schedules.v1.ScheduleCreated"
            && self.event_store.events(&event.stream_id).is_empty()
        {
            self.event_store.seed(event);
        }
    }

    /// Processes the latest event the aggregate appended (the armed occurrence
    /// or its completion) as if the stream delivered it at `position`.
    async fn process_armed(&self, id: &str, position: u64) -> Processed {
        let mut event = self.event_store.events(id).pop().expect("an armed event");
        event.stream_position = StreamPosition::try_new(position).unwrap();
        self.processor
            .process(&event, recorded_at())
            .await
            .expect("durable outcome")
    }
}

fn now() -> DateTime<Utc> {
    recorded_at()
}

fn message() -> ScheduleMessage {
    ScheduleMessage {
        content: MessageContent::json(r#"{"ok":true}"#),
        headers: ScheduleHeaders::default(),
    }
}

fn created(id: &str, status: ScheduleEventStatus, schedule: Schedule) -> v1::ScheduleEvent {
    created_with_delivery(id, status, schedule, Delivery::nats_event("agent.run").unwrap())
}

fn created_with_delivery(
    id: &str,
    status: ScheduleEventStatus,
    schedule: Schedule,
    delivery: Delivery,
) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleCreated {
                schedule_id: schedule_id(id).to_string(),
                status: MessageField::some(v1::ScheduleStatus::from(status)),
                schedule: MessageField::some(v1::Schedule::try_from(&ScheduleEventSchedule::from(&schedule)).unwrap()),
                delivery: MessageField::some(v1::Delivery::try_from(&ScheduleEventDelivery::from(&delivery)).unwrap()),
                message: MessageField::some(v1::Message::from(&MessageEnvelope::from(&message()))),
            }
            .into(),
        ),
    }
}

fn paused(id: &str) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::SchedulePaused {
                schedule_id: schedule_id(id).to_string(),
            }
            .into(),
        ),
    }
}

fn resumed(id: &str) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleResumed {
                schedule_id: schedule_id(id).to_string(),
            }
            .into(),
        ),
    }
}

fn removed(id: &str) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleRemoved {
                schedule_id: schedule_id(id).to_string(),
            }
            .into(),
        ),
    }
}

fn occurrence_recorded(id: &str, occurrence_sequence: u64, occurrence_at: &str) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleOccurrenceRecorded {
                expired: None,
                schedule_id: schedule_id(id).to_string(),
                occurrence_sequence: Some(occurrence_sequence),
                occurrence_at: MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(
                    &DateTime::parse_from_rfc3339(occurrence_at).unwrap().with_timezone(&Utc),
                )),
                recorded_at: MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(&recorded_at())),
            }
            .into(),
        ),
    }
}

fn occurrence_scheduled(id: &str, occurrence_at: &str) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleOccurrenceScheduled {
                schedule_id: schedule_id(id).to_string(),
                occurrence_sequence: Some(2),
                occurrence_at: MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(
                    &DateTime::parse_from_rfc3339(occurrence_at).unwrap().with_timezone(&Utc),
                )),
                scheduled_at: MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(&recorded_at())),
            }
            .into(),
        ),
    }
}

fn completed(id: &str) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleCompleted {
                schedule_id: schedule_id(id).to_string(),
                last_occurrence_sequence: Some(2),
            }
            .into(),
        ),
    }
}

fn every() -> Schedule {
    Schedule::every(Duration::from_secs(30)).unwrap()
}

fn checkpoint_record(id: &str, schedule: Schedule, delivery: Delivery) -> ScheduleCheckpointRecord {
    ScheduleCheckpointRecord {
        schedule_id: schedule_id(id),
        status: ScheduleStatus::Scheduled,
        schedule,
        delivery,
        message: message(),
        last_applied_stream_position: StreamPosition::try_new(1).unwrap(),
        last_applied_event_id: Some("event-1".to_string()),
        last_outcome: ReconcileOutcome::Published,
    }
}

fn key_for_stream(id: &str) -> crate::commands::domain::ScheduleId {
    schedule_id(id)
}

#[test]
fn unsupported_outcome_has_a_metric_label() {
    assert_eq!(ProcessedOutcome::Unsupported.metric_label(), "unsupported");
}

#[tokio::test]
async fn enabled_create_arms_and_persists() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    let processed = harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;

    assert_eq!(processed.outcome, ProcessedOutcome::Published);
    assert_eq!(processed.ack, AckAction::Ack);
    assert_eq!(harness.event_store.events(id).len(), 2);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
    assert!(harness.kv.contains(&harness.checkpoint_key(id)));

    let published = harness.process_armed(id, 2).await;
    assert_eq!(published.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
}

#[tokio::test]
async fn enabled_create_matches_the_e2e_io_contract_with_mocks() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    let key = key_for_stream(id);
    let subject = harness.subject(id);
    let event = created(id, ScheduleEventStatus::Scheduled, every());
    harness.process(&event, id, 1).await;
    let armed = harness.event_store.events(id).pop().unwrap();
    let event_id = armed.event.id.to_string();

    let processed = harness.processor.process(&armed, now()).await.unwrap();

    assert_eq!(processed.outcome, ProcessedOutcome::Published);
    assert_eq!(processed.ack, AckAction::Ack);
    assert_eq!(harness.execution.scheduled_count(subject.as_str()), 1);

    // Every kind fires through the scheduler-owned wakeup, one interval after
    // the schedule was armed.
    let headers = harness.execution.headers_for(subject.as_str()).unwrap();
    assert_eq!(
        headers.get("Nats-Schedule").unwrap().as_str(),
        "@at 2026-06-04T00:00:30Z"
    );
    assert_eq!(
        headers.get("Nats-Schedule-Target").unwrap().as_str(),
        ScheduleSubject::rrule_wakeup(&key).as_str()
    );
    assert!(
        headers
            .get("Nats-Msg-Id")
            .unwrap()
            .as_str()
            .starts_with(&format!("{event_id}:"))
    );
    assert_eq!(headers.get("Content-Type").unwrap().as_str(), "application/json");
    assert_eq!(headers.get("Trogon-Schedule-Id").unwrap().as_str(), key.to_string());
    assert_eq!(
        harness.execution.payload_for(subject.as_str()).unwrap().as_ref(),
        format!(r#"{{"schedule_id":"{key}","occurrence_at":"2026-06-04T00:00:30Z"}}"#).as_bytes()
    );

    let checkpoint = ScheduleCheckpointStore::new(harness.kv.clone())
        .load(&key)
        .await
        .unwrap()
        .unwrap()
        .record;
    assert_eq!(checkpoint.schedule_id, key);
    assert_eq!(checkpoint.key(), &key);
    assert_eq!(checkpoint.subject(), subject);
    assert_eq!(checkpoint.status, ScheduleStatus::Scheduled);
    assert_eq!(checkpoint.last_applied_stream_position.as_u64(), 2);
    assert_eq!(checkpoint.last_applied_event_id.as_deref(), Some(event_id.as_str()));
    assert_eq!(checkpoint.last_outcome, ReconcileOutcome::Published);
    assert_eq!(checkpoint.message.content.as_slice(), br#"{"ok":true}"#);
    assert_eq!(checkpoint.message.content.content_type().as_str(), "application/json");
}

#[tokio::test]
async fn trace_context_is_present_on_the_execution_publish() {
    opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    let traceparent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let headers = Headers::one(HeaderName::new("traceparent").unwrap(), traceparent).unwrap();
    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    let event = occurrence_scheduled(id, "2026-06-04T00:00:30Z");

    self_process_with_headers(&harness, &event, id, 2, headers).await;

    let published = harness.execution.headers_for(harness.subject(id).as_str()).unwrap();
    assert!(
        published
            .get("traceparent")
            .unwrap()
            .as_str()
            .contains("4bf92f3577b34da6a3ce929d0e0e4736"),
        "execution publish carries the originating trace"
    );
}

async fn self_process_with_headers(
    harness: &Harness,
    event: &v1::ScheduleEvent,
    id: &str,
    position: u64,
    headers: Headers,
) -> Processed {
    harness
        .processor
        .process(&stream_event_with_headers(event, id, position, headers), now())
        .await
        .expect("durable outcome")
}

#[tokio::test]
async fn past_due_at_completes_without_publishing() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c20";
    let past = Schedule::At {
        at: DateTime::parse_from_rfc3339("2000-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
    };

    let armed = harness
        .process(&created(id, ScheduleEventStatus::Scheduled, past), id, 1)
        .await;
    assert_eq!(armed.outcome, ProcessedOutcome::Published);
    let completed = harness.process_armed(id, 2).await;

    assert_eq!(completed.outcome, ProcessedOutcome::Expired);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
    assert_eq!(harness.execution.scheduled_count("agent.run"), 0);
}

#[tokio::test]
async fn enabled_rrule_arms_then_publishes_the_next_one_shot_wakeup() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let wakeup = ScheduleSubject::rrule_wakeup(&key_for_stream(id));
    let create = crate::CreateSchedule {
        catchup_window: None,
        id: schedule_id(id),
        status: ScheduleEventStatus::Scheduled,
        schedule: Schedule::rrule("2026-06-03T00:00:00Z", "FREQ=DAILY;COUNT=2", None).unwrap(),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: message(),
    };
    CommandExecution::new(&harness.event_store, &create)
        .execute()
        .await
        .expect("seed schedule");

    // Created arms the occurrence; the Scheduled event publishes the wakeup.
    let events = harness.event_store.events(id);
    harness.process_stream(&events[0]).await;
    let events = harness.event_store.events(id);
    let published = harness.process_stream(&events[1]).await;

    assert_eq!(published.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
    let headers = harness.execution.headers_for(harness.subject(id).as_str()).unwrap();
    assert_eq!(
        headers.get("Nats-Schedule").unwrap().as_str(),
        "@at 2026-06-04T00:00:00Z"
    );
    assert_eq!(headers.get("Nats-Schedule-Target").unwrap().as_str(), wakeup.as_str());
    assert_eq!(
        harness
            .execution
            .payload_for(harness.subject(id).as_str())
            .unwrap()
            .as_ref(),
        format!(
            r#"{{"schedule_id":"{}","occurrence_at":"2026-06-04T00:00:00Z"}}"#,
            schedule_id(id)
        )
        .as_bytes()
    );
}

#[tokio::test]
async fn rrule_recorded_dispatches_scheduled_publishes_and_completed_expires() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";

    // Seed the schedule into the event store so the arm command can read it.
    let create = crate::CreateSchedule {
        catchup_window: None,
        id: schedule_id(id),
        status: ScheduleEventStatus::Scheduled,
        schedule: Schedule::rrule("2026-06-03T00:00:00Z", "FREQ=DAILY;COUNT=3", None).unwrap(),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: message(),
    };
    CommandExecution::new(&harness.event_store, &create)
        .execute()
        .await
        .expect("seed schedule");

    // Processing ScheduleCreated arms the next occurrence via the aggregate
    // (no recurrence math in the processor) and publishes no wakeup itself.
    let created_events = harness.event_store.events(id);
    let armed = harness.process_stream(&created_events[0]).await;
    assert_eq!(armed.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);

    // The aggregate emitted ScheduleOccurrenceScheduled (06-03 is before the
    // grace floor of now=06-04, so the first armed occurrence is 06-04).
    let armed_events = harness.event_store.events(id);
    assert_eq!(armed_events.len(), 2);
    let published = harness.process_stream(&armed_events[1]).await;
    assert_eq!(published.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
    assert_eq!(
        harness
            .execution
            .headers_for(harness.subject(id).as_str())
            .unwrap()
            .get("Nats-Schedule")
            .unwrap()
            .as_str(),
        "@at 2026-06-04T00:00:00Z"
    );

    // A recorded occurrence only dispatches the user message; it never
    // computes or publishes the next wakeup.
    let dispatched = harness
        .process(&occurrence_recorded(id, 1, "2026-06-04T00:00:00Z"), id, 3)
        .await;
    assert_eq!(dispatched.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.execution.scheduled_count("agent.run"), 1);
    assert_eq!(
        harness.execution.payload_for("agent.run").unwrap().as_ref(),
        br#"{"ok":true}"#
    );
    let dispatch_headers = harness.execution.headers_for("agent.run").unwrap();
    assert_eq!(
        dispatch_headers
            .get("Trogon-Schedule-Occurrence-Sequence")
            .unwrap()
            .as_str(),
        "1"
    );
    assert_eq!(
        dispatch_headers.get("Trogon-Schedule-Occurrence-At").unwrap().as_str(),
        "2026-06-04T00:00:00Z"
    );
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);

    // A scheduled occurrence publishes exactly the planned wakeup.
    let scheduled = harness
        .process(&occurrence_scheduled(id, "2026-06-05T00:00:00Z"), id, 4)
        .await;
    assert_eq!(scheduled.outcome, ProcessedOutcome::Published);
    assert_eq!(
        harness
            .execution
            .headers_for(harness.subject(id).as_str())
            .unwrap()
            .get("Nats-Schedule")
            .unwrap()
            .as_str(),
        "@at 2026-06-05T00:00:00Z"
    );

    // Completion purges the execution subject and expires the checkpoint.
    let expired = harness.process(&completed(id), id, 5).await;
    assert_eq!(expired.outcome, ProcessedOutcome::Expired);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
    let checkpoint = ScheduleCheckpointStore::new(harness.kv.clone())
        .load(&key_for_stream(id))
        .await
        .unwrap()
        .unwrap()
        .record;
    assert_eq!(checkpoint.status, ScheduleStatus::Expired);
}

#[tokio::test]
async fn arm_is_idempotent_when_already_armed() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let create = crate::CreateSchedule {
        catchup_window: None,
        id: schedule_id(id),
        status: ScheduleEventStatus::Scheduled,
        schedule: Schedule::rrule("2026-06-03T00:00:00Z", "FREQ=DAILY;COUNT=3", None).unwrap(),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: message(),
    };
    CommandExecution::new(&harness.event_store, &create)
        .execute()
        .await
        .expect("seed schedule");
    CommandExecution::new(
        &harness.event_store,
        &crate::ScheduleNextOccurrence::new(schedule_id(id), recorded_at()),
    )
    .execute()
    .await
    .expect("arm once");
    let armed_len = harness.event_store.events(id).len();
    assert_eq!(armed_len, 2);

    // Reprocessing ScheduleCreated re-issues the arm command, but the schedule
    // is already armed, so it must be an idempotent no-op (no second Scheduled).
    let created = harness.event_store.events(id);
    let processed = harness.process_stream(&created[0]).await;
    assert_eq!(processed.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.event_store.events(id).len(), armed_len);
}

#[tokio::test]
async fn arm_is_idempotent_when_completion_was_appended_before_checkpoint_save() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let create = crate::CreateSchedule {
        catchup_window: None,
        id: schedule_id(id),
        status: ScheduleEventStatus::Scheduled,
        schedule: Schedule::rrule("2026-06-03T00:00:00Z", "FREQ=DAILY;COUNT=1", None).unwrap(),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: message(),
    };
    CommandExecution::new(&harness.event_store, &create)
        .execute()
        .await
        .expect("seed schedule");

    let created = harness.event_store.events(id);
    harness.kv.fail_next_create();
    let retry = harness.processor.process(&created[0], recorded_at()).await.unwrap_err();
    assert!(matches!(retry, RetryableError::Checkpoint { .. }));
    assert_eq!(harness.event_store.events(id).len(), 2);

    let processed = harness.process_stream(&created[0]).await;
    assert_eq!(processed.outcome, ProcessedOutcome::Published);

    let completed = harness.event_store.events(id);
    let expired = harness.process_stream(&completed[1]).await;
    assert_eq!(expired.outcome, ProcessedOutcome::Expired);
}

#[tokio::test]
async fn arm_retries_a_missing_schedule_and_settles_a_deleted_one() {
    let harness = Harness::new();
    let trace_headers = HeaderMap::new();

    let missing = harness
        .processor
        .apply_action(
            &ReconcileAction::ArmNext {
                schedule_id: schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c14"),
                now: recorded_at(),
            },
            "event-missing",
            command_id(),
            recorded_at(),
            &trace_headers,
        )
        .await
        .unwrap_err();
    assert!(matches!(missing, RetryableError::ArmSchedule { .. }));

    CommandExecution::new(
        &harness.event_store,
        &crate::CreateSchedule {
            catchup_window: None,
            id: schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c18"),
            status: ScheduleEventStatus::Scheduled,
            schedule: Schedule::rrule("2026-06-03T00:00:00Z", "FREQ=DAILY;COUNT=3", None).unwrap(),
            delivery: Delivery::nats_event("agent.run").unwrap(),
            message: message(),
        },
    )
    .execute()
    .await
    .expect("seed schedule");
    CommandExecution::new(
        &harness.event_store,
        &crate::RemoveSchedule::new(schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c18")),
    )
    .execute()
    .await
    .expect("delete schedule");

    harness
        .processor
        .apply_action(
            &ReconcileAction::ArmNext {
                schedule_id: schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c18"),
                now: recorded_at(),
            },
            "event-deleted",
            command_id(),
            recorded_at(),
            &trace_headers,
        )
        .await
        .unwrap();
    assert_eq!(harness.event_store.events("0198fa2f6d0a7b1a8cf9f762e73a1c18").len(), 2);
}

#[tokio::test]
async fn rrule_pause_purges_then_resume_rearms() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let create = crate::CreateSchedule {
        catchup_window: None,
        id: schedule_id(id),
        status: ScheduleEventStatus::Scheduled,
        schedule: Schedule::rrule("2026-06-03T00:00:00Z", "FREQ=DAILY;COUNT=3", None).unwrap(),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: message(),
    };
    CommandExecution::new(&harness.event_store, &create)
        .execute()
        .await
        .expect("seed schedule");

    // Created -> arm -> publish the first wakeup.
    let events = harness.event_store.events(id);
    harness.process_stream(&events[0]).await;
    let events = harness.event_store.events(id);
    harness.process_stream(&events[1]).await;
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);

    // Pause purges the live timer.
    CommandExecution::new(&harness.event_store, &crate::PauseSchedule::new(schedule_id(id)))
        .execute()
        .await
        .expect("pause");
    let events = harness.event_store.events(id);
    let paused = harness.process_stream(events.last().unwrap()).await;
    assert_eq!(paused.outcome, ProcessedOutcome::Purged);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);

    // Resume re-arms a fresh occurrence and re-publishes the wakeup.
    CommandExecution::new(&harness.event_store, &crate::ResumeSchedule::new(schedule_id(id)))
        .execute()
        .await
        .expect("resume");
    let events = harness.event_store.events(id);
    harness.process_stream(events.last().unwrap()).await; // Resumed -> ArmNext -> Scheduled
    let events = harness.event_store.events(id);
    harness.process_stream(events.last().unwrap()).await; // Scheduled -> publish wakeup
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
}

#[tokio::test]
async fn paused_rrule_recorded_occurrence_still_dispatches_user_message() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let create = crate::CreateSchedule {
        catchup_window: None,
        id: schedule_id(id),
        status: ScheduleEventStatus::Scheduled,
        schedule: Schedule::rrule("2026-06-03T00:00:00Z", "FREQ=DAILY;COUNT=3", None).unwrap(),
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: message(),
    };
    CommandExecution::new(&harness.event_store, &create)
        .execute()
        .await
        .expect("seed schedule");

    let events = harness.event_store.events(id);
    harness.process_stream(&events[0]).await;
    let events = harness.event_store.events(id);
    harness.process_stream(&events[1]).await;
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);

    CommandExecution::new(&harness.event_store, &crate::PauseSchedule::new(schedule_id(id)))
        .execute()
        .await
        .expect("pause");
    let events = harness.event_store.events(id);
    let paused = harness.process_stream(events.last().unwrap()).await;
    assert_eq!(paused.outcome, ProcessedOutcome::Purged);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);

    let occurrence_at = DateTime::parse_from_rfc3339("2026-06-04T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    CommandExecution::new(
        &harness.event_store,
        &crate::RecordScheduleOccurrence::new(schedule_id(id), occurrence_at, recorded_at()),
    )
    .execute()
    .await
    .expect("record paused occurrence");

    let events = harness.event_store.events(id);
    let dispatched = harness.process_stream(events.last().unwrap()).await;
    assert_eq!(dispatched.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.execution.scheduled_count("agent.run"), 1);
    assert_eq!(
        harness.execution.payload_for("agent.run").unwrap().as_ref(),
        br#"{"ok":true}"#
    );
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);

    let checkpoint = ScheduleCheckpointStore::new(harness.kv.clone())
        .load(&key_for_stream(id))
        .await
        .unwrap()
        .unwrap()
        .record;
    assert_eq!(checkpoint.status, ScheduleStatus::Paused);
}

#[tokio::test]
async fn direct_dispatch_action_uses_the_event_id_without_disambiguation() {
    let harness = Harness::new();
    let request = crate::processor::execution::reconciliation::DispatchRequest::build_occurrence(
        &schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c15"),
        ScheduleOccurrenceSequence::try_new(1).unwrap(),
        recorded_at(),
        &Delivery::nats_event("agent.run").unwrap(),
        &message(),
    )
    .unwrap();
    let trace_headers = HeaderMap::new();

    harness
        .processor
        .apply_action(
            &ReconcileAction::Dispatch(request),
            "event-2",
            command_id(),
            recorded_at(),
            &trace_headers,
        )
        .await
        .unwrap();

    assert_eq!(harness.execution.scheduled_count("agent.run"), 1);
    let headers = harness.execution.headers_for("agent.run").unwrap();
    assert_eq!(headers.get("Nats-Msg-Id").unwrap().as_str(), "event-2");
    assert_eq!(
        harness.execution.payload_for("agent.run").unwrap().as_ref(),
        br#"{"ok":true}"#
    );
}

#[tokio::test]
async fn rrule_occurrence_event_reports_missing_checkpoints() {
    let harness = Harness::new();

    let error = harness
        .processor
        .process(
            &stream_event(
                &occurrence_recorded("0198fa2f6d0a7b1a8cf9f762e73a1c14", 1, "2026-06-04T00:00:00Z"),
                "0198fa2f6d0a7b1a8cf9f762e73a1c14",
                2,
            ),
            now(),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, RetryableError::MissingCheckpoint { .. }));
}

#[tokio::test]
async fn every_recorded_occurrence_dispatches_with_occurrence_identity() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let record = checkpoint_record(id, every(), Delivery::nats_event("agent.run").unwrap());
    ScheduleCheckpointStore::new(harness.kv.clone())
        .save(&record, None)
        .await
        .unwrap();

    let processed = harness
        .process(&occurrence_recorded(id, 3, "2026-06-04T00:00:30Z"), id, 2)
        .await;

    assert_eq!(processed.outcome, ProcessedOutcome::Published);
    let headers = harness.execution.headers_for("agent.run").unwrap();
    assert_eq!(
        headers.get("Trogon-Schedule-Occurrence-Sequence").unwrap().as_str(),
        "3"
    );
    assert_eq!(
        headers.get("Trogon-Schedule-Occurrence-At").unwrap().as_str(),
        "2026-06-04T00:00:30Z"
    );
}

#[tokio::test]
async fn rrule_occurrence_event_rejects_scheduler_internal_targets() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let rrule = Schedule::rrule("2026-06-03T00:00:00Z", "FREQ=DAILY;COUNT=2", None).unwrap();
    let record = checkpoint_record(id, rrule, Delivery::nats_event(harness.subject(id).as_str()).unwrap());
    ScheduleCheckpointStore::new(harness.kv.clone())
        .save(&record, None)
        .await
        .unwrap();

    let processed = harness
        .process(&occurrence_recorded(id, 1, "2026-06-03T00:00:00Z"), id, 2)
        .await;

    assert_eq!(processed.outcome, ProcessedOutcome::DurableFailure);
}

#[tokio::test]
async fn paused_create_stores_without_publishing() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    let processed = harness
        .process(&created(id, ScheduleEventStatus::Paused, every()), id, 1)
        .await;

    assert_eq!(processed.outcome, ProcessedOutcome::StoredPaused);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
    assert!(harness.kv.contains(&harness.checkpoint_key(id)));
}

#[tokio::test]
async fn pause_then_resume_purges_then_rearms() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.process_armed(id, 2).await;
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);

    let paused = harness.process(&paused(id), id, 3).await;
    assert_eq!(paused.outcome, ProcessedOutcome::Purged);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);

    let resumed = harness.process(&resumed(id), id, 4).await;
    assert_eq!(resumed.outcome, ProcessedOutcome::Published);
    harness.process_armed(id, 5).await;
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
}

#[tokio::test]
async fn remove_purges_and_marks_removed() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    let removed = harness.process(&removed(id), id, 2).await;

    assert_eq!(removed.outcome, ProcessedOutcome::Purged);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
}

#[tokio::test]
async fn duplicate_redelivery_after_ack_is_a_no_op() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    let record = stream_event(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1);

    harness.process_stream(&record).await;
    assert_eq!(harness.event_store.events(id).len(), 2);

    let again = harness.process_stream(&record).await;
    assert_eq!(again.outcome, ProcessedOutcome::DuplicateStale);
    assert_eq!(harness.event_store.events(id).len(), 2);
}

#[tokio::test]
async fn stale_record_below_watermark_is_a_no_op() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 4)
        .await;
    harness.process_armed(id, 5).await;
    // A record below the stored watermark (position 3 < 5).
    let stale = harness.process(&paused(id), id, 3).await;
    assert_eq!(stale.outcome, ProcessedOutcome::DuplicateStale);
    // The schedule was not purged by the stale pause.
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
}

#[tokio::test]
async fn crash_after_execution_schedule_write_before_checkpoint_write_retries_and_converges() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    // Arming succeeds, but the checkpoint create fails transiently.
    let event = stream_event(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1);
    harness.seed_creation(&event);
    harness.kv.fail_next_create();

    let error = harness.processor.process(&event, now()).await.unwrap_err();
    assert!(matches!(error, RetryableError::Checkpoint { .. }));
    assert!(!harness.kv.contains(&harness.checkpoint_key(id)));

    // Redelivery finds the occurrence already armed, so it converges to
    // exactly one armed occurrence and the checkpoint write now succeeds.
    let retried = harness.process_stream(&event).await;
    assert_eq!(retried.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.event_store.events(id).len(), 2);
    assert!(harness.kv.contains(&harness.checkpoint_key(id)));
}

#[tokio::test]
async fn transient_execution_schedule_failure_does_not_advance_checkpoint() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.execution.fail_next_publish();

    let mut armed = harness.event_store.events(id).pop().unwrap();
    armed.stream_position = StreamPosition::try_new(2).unwrap();
    let error = harness.processor.process(&armed, now()).await.unwrap_err();

    assert!(matches!(error, RetryableError::ExecutionSchedule { .. }));
    let checkpoint = ScheduleCheckpointStore::new(harness.kv.clone())
        .load(&key_for_stream(id))
        .await
        .unwrap()
        .unwrap()
        .record;
    assert_eq!(checkpoint.last_applied_stream_position.as_u64(), 1);
}

#[tokio::test]
async fn malformed_record_is_durably_recorded_before_term() {
    let harness = Harness::new();

    let processed = harness
        .processor
        .process(&malformed_stream_event(9), now())
        .await
        .expect("durable outcome");

    assert_eq!(processed.outcome, ProcessedOutcome::DurableFailure);
    assert_eq!(processed.ack, AckAction::Term);
    assert!(harness.kv.contains("failure.v1.SCHEDULER_SCHEDULE_EVENTS.9"));
}

#[tokio::test]
async fn foreign_event_is_skipped_and_acked() {
    let harness = Harness::new();

    let processed = harness
        .processor
        .process(&foreign_stream_event(4), now())
        .await
        .expect("durable outcome");

    assert_eq!(processed.outcome, ProcessedOutcome::SkippedForeign);
    assert_eq!(processed.ack, AckAction::Ack);
}

#[tokio::test]
async fn decoded_foreign_event_is_skipped_and_acked() {
    let harness = Harness::new();

    let processed = harness
        .processor
        .process_decoded(&foreign_stream_event(4), DecodedScheduleEvent::Foreign, now())
        .await
        .expect("durable outcome");

    assert_eq!(processed.outcome, ProcessedOutcome::SkippedForeign);
    assert_eq!(processed.ack, AckAction::Ack);
}

#[tokio::test]
async fn a_schedule_recorded_before_ids_were_prefixed_keeps_running() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    let mut creation = created(id, ScheduleEventStatus::Scheduled, every());
    let Some(v1::__buffa::oneof::schedule_event::Event::ScheduleCreated(inner)) = &mut creation.event else {
        panic!("expected a creation");
    };
    inner.schedule_id = id.to_string();
    let pause = v1::ScheduleEvent {
        event: Some(
            v1::SchedulePaused {
                schedule_id: id.to_string(),
            }
            .into(),
        ),
    };

    assert_eq!(
        harness.process(&creation, id, 1).await.outcome,
        ProcessedOutcome::Published
    );
    assert_eq!(harness.process_armed(id, 2).await.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
    harness.process(&pause, id, 3).await;
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
}

#[tokio::test]
async fn mismatched_stream_routing_is_durably_recorded_before_term() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    let mut event = stream_event(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1);
    event.stream_id = "wrong-stream".to_string();

    let processed = harness.processor.process(&event, now()).await.expect("durable outcome");

    assert_eq!(processed.outcome, ProcessedOutcome::DurableFailure);
    assert_eq!(processed.ack, AckAction::Term);
    assert!(harness.kv.contains("failure.v1.SCHEDULER_SCHEDULE_EVENTS.1"));
}

#[tokio::test]
async fn schedule_change_without_checkpoint_is_a_transient_retry_not_a_poison() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    // A pause arrives before any checkpoint exists (e.g. KV loss before replay).
    let error = harness
        .processor
        .process(&stream_event(&paused(id), id, 2), now())
        .await
        .unwrap_err();

    assert!(matches!(error, RetryableError::MissingCheckpoint { .. }));
    assert_eq!(
        error.to_string(),
        format!(
            "no checkpoint yet for schedule '{}', retrying",
            schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c01")
        )
    );
    // It is not written as a poison record.
    assert!(!harness.kv.contains("failure.v1.SCHEDULER_SCHEDULE_EVENTS.2"));
    let _ = schedule_id(id);
}

#[tokio::test]
async fn stale_corrupt_checkpoint_create_redelivery_repairs_the_record() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.kv.corrupt_definition(&harness.checkpoint_key(id));

    let again = harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    assert_eq!(again.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.event_store.events(id).len(), 2);

    let checkpoint = ScheduleCheckpointStore::new(harness.kv.clone())
        .load(&key_for_stream(id))
        .await
        .expect("repaired checkpoint decodes")
        .unwrap()
        .record;
    assert_eq!(checkpoint.status, ScheduleStatus::Scheduled);
    assert_eq!(checkpoint.last_applied_stream_position.as_u64(), 1);
}

#[tokio::test]
async fn truncated_corrupt_checkpoint_redelivery_repairs_then_resume_succeeds() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    // Truncate the blob inside the trailing nested snapshot; the envelope
    // fields parsed before the truncation point identify the duplicate.
    harness.kv.truncate_tail(&harness.checkpoint_key(id), 5);

    let again = harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    assert_eq!(again.outcome, ProcessedOutcome::Published);
    assert_eq!(harness.event_store.events(id).len(), 2);

    // The rewritten record is decodable again, so a later pause/resume
    // cycle reconciles instead of hitting the corrupt path.
    let paused = harness.process(&paused(id), id, 2).await;
    assert_eq!(paused.outcome, ProcessedOutcome::Purged);
    let resumed = harness.process(&resumed(id), id, 3).await;
    assert_eq!(resumed.outcome, ProcessedOutcome::Published);
}

#[tokio::test]
async fn corrupt_resumed_duplicate_acks_without_repair() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.process(&paused(id), id, 2).await;
    let resumed = stream_event(&resumed(id), id, 3);
    harness.process_stream(&resumed).await;
    harness.kv.truncate_tail(&harness.checkpoint_key(id), 5);

    let again = harness.process_stream(&resumed).await;

    assert_eq!(again.outcome, ProcessedOutcome::DuplicateStale);
    assert_eq!(again.ack, AckAction::Ack);
}

#[tokio::test]
async fn inflated_corrupt_watermark_does_not_skip_newer_events() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.process_armed(id, 2).await;
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
    harness.kv.corrupt_definition(&harness.checkpoint_key(id));
    harness.kv.inflate_watermark(&harness.checkpoint_key(id), 99);

    let processed = harness.process(&paused(id), id, 3).await;
    assert_eq!(processed.outcome, ProcessedOutcome::Purged);
    assert_eq!(processed.ack, AckAction::Ack);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
}

#[tokio::test]
async fn corrupt_cached_checkpoint_control_event_purges_and_overwrites_tombstone() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.process_armed(id, 2).await;
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 1);
    // Corrupt the rebuildable cache entry so it can no longer be decoded.
    harness.kv.corrupt(&harness.checkpoint_key(id));

    let processed = harness.process(&paused(id), id, 3).await;
    assert_eq!(processed.outcome, ProcessedOutcome::Purged);
    assert_eq!(processed.ack, AckAction::Ack);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);

    let checkpoint = ScheduleCheckpointStore::new(harness.kv.clone())
        .load(&key_for_stream(id))
        .await
        .unwrap()
        .unwrap()
        .record;
    assert_eq!(checkpoint.status, ScheduleStatus::Paused);
    assert_eq!(checkpoint.last_applied_stream_position.as_u64(), 3);

    let processed = harness
        .processor
        .process(&stream_event(&resumed(id), id, 4), now())
        .await
        .expect("durable outcome");
    assert_eq!(processed.outcome, ProcessedOutcome::DurableFailure);
    assert_eq!(processed.ack, AckAction::Term);
}

#[tokio::test]
async fn corrupt_cached_checkpoint_create_event_rebuilds_checkpoint() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.kv.corrupt(&harness.checkpoint_key(id));

    let processed = harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 2)
        .await;

    assert_eq!(processed.outcome, ProcessedOutcome::Published);
    assert_eq!(processed.ack, AckAction::Ack);
    assert_eq!(harness.event_store.events(id).len(), 2);

    let checkpoint = ScheduleCheckpointStore::new(harness.kv.clone())
        .load(&key_for_stream(id))
        .await
        .unwrap()
        .unwrap()
        .record;
    assert_eq!(checkpoint.status, ScheduleStatus::Scheduled);
    assert_eq!(checkpoint.last_applied_stream_position.as_u64(), 2);
}

#[tokio::test]
async fn transient_load_failure_is_retried() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    harness.kv.fail_next_entry();

    let error = harness
        .processor
        .process(
            &stream_event(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1),
            now(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, RetryableError::Checkpoint { .. }));
    assert_eq!(
        error.to_string(),
        "transient checkpoint failure: scheduler checkpoint backend failed: failed getting entry"
    );
}

#[tokio::test]
async fn transient_purge_failure_is_retried() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;

    harness.execution.fail_next_purge();
    let error = harness
        .processor
        .process(&stream_event(&paused(id), id, 2), now())
        .await
        .unwrap_err();
    assert!(matches!(error, RetryableError::ExecutionSchedule { .. }));
    assert_eq!(
        error.to_string(),
        "transient execution schedule failure: execution subject purge failed: simulated purge failure"
    );
}

#[tokio::test]
async fn checkpoint_create_race_loser_acks_duplicate_stale() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    // The winner already applied position 1 and saved its checkpoint.
    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    assert_eq!(harness.event_store.events(id).len(), 2);

    // The loser loaded before the winner's first write landed, so it sees
    // no checkpoint and its save is a create that hits AlreadyExists.
    harness.kv.miss_next_entry();
    let processed = harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;

    assert_eq!(processed.outcome, ProcessedOutcome::DuplicateStale);
    assert_eq!(processed.ack, AckAction::Ack);
    // The loser's arm found the occurrence already armed and appended nothing.
    assert_eq!(harness.event_store.events(id).len(), 2);
}

#[tokio::test]
async fn checkpoint_update_cas_loss_retries_and_converges() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;

    // The update loses a CAS race; the reloaded checkpoint does not cover
    // this position yet, so the record retries instead of poisoning.
    harness.kv.conflict_next_update();
    let error = harness
        .processor
        .process(&stream_event(&paused(id), id, 2), now())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        RetryableError::Checkpoint {
            source: CheckpointStoreError::Conflict
        }
    ));
    assert!(!harness.kv.contains("failure.v1.SCHEDULER_SCHEDULE_EVENTS.2"));

    // Redelivery reconciles against the fresh checkpoint and converges.
    let retried = harness.process(&paused(id), id, 2).await;
    assert_eq!(retried.outcome, ProcessedOutcome::Purged);
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
}

#[tokio::test]
async fn transient_checkpoint_update_failure_is_retried() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;

    // The remove purges fine, but the checkpoint update write fails transiently.
    harness.kv.fail_next_update();
    let error = harness
        .processor
        .process(&stream_event(&removed(id), id, 2), now())
        .await
        .unwrap_err();
    assert!(matches!(error, RetryableError::Checkpoint { .. }));
}

#[tokio::test]
async fn kv_loss_is_recovered_by_replaying_creation() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    assert!(harness.kv.contains(&harness.checkpoint_key(id)));

    // Lose the rebuildable checkpoint cache.
    harness.kv.clear();
    assert!(!harness.kv.contains(&harness.checkpoint_key(id)));

    // A durable reset replays creation (DeliverPolicy::All); the checkpoint is
    // rebuilt and the schedule keeps exactly one armed occurrence.
    let replayed = harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    assert_eq!(replayed.outcome, ProcessedOutcome::Published);
    assert!(harness.kv.contains(&harness.checkpoint_key(id)));
    assert_eq!(harness.event_store.events(id).len(), 2);
}

#[test]
fn record_redelivery_is_infallible() {
    Harness::new().processor.record_redelivery();
}

#[tokio::test]
async fn corrupt_cached_checkpoint_resume_event_is_poisoned() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.kv.corrupt(&harness.checkpoint_key(id));

    let processed = harness.process(&resumed(id), id, 2).await;

    assert_eq!(processed.outcome, ProcessedOutcome::DurableFailure);
    assert_eq!(processed.ack, AckAction::Term);
}

#[test]
fn outcome_from_maps_duplicate_stale() {
    assert_eq!(
        outcome_from(ReconcileOutcome::DuplicateStale),
        ProcessedOutcome::DuplicateStale
    );
    assert_eq!(
        outcome_from(ReconcileOutcome::Unsupported),
        ProcessedOutcome::Unsupported
    );
    assert_eq!(
        outcome_from(ReconcileOutcome::Unknown),
        ProcessedOutcome::DuplicateStale
    );
}

#[test]
fn recover_corrupt_checkpoint_without_revision_is_a_no_op() {
    let change = ScheduleChange::Paused {
        schedule_id: schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c01"),
    };
    assert!(
        recover_corrupt_checkpoint(&change, StreamPosition::try_new(2).unwrap(), Some("evt"), None, now())
            .unwrap()
            .is_none()
    );
}

#[test]
fn recover_corrupt_checkpoint_removed_event_purges() {
    let id = schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c01");
    let change = ScheduleChange::Removed {
        schedule_id: id.clone(),
    };
    let recovery = recover_corrupt_checkpoint(
        &change,
        StreamPosition::try_new(2).unwrap(),
        Some("evt"),
        Some(1),
        now(),
    )
    .unwrap()
    .expect("removed corrupt recovery should purge");

    assert!(matches!(recovery.action, ReconcileAction::Purge(_)));
    assert_eq!(recovery.next_checkpoint.status, ScheduleStatus::Removed);
}

#[tokio::test]
async fn schedule_request_failure_during_create_is_poisoned() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    let subject = ScheduleSubject::execution(&key_for_stream(id));
    let delivery = Delivery::nats_event(subject.as_str()).unwrap();

    let processed = harness
        .process(
            &created_with_delivery(id, ScheduleEventStatus::Scheduled, every(), delivery),
            id,
            1,
        )
        .await;

    assert_eq!(processed.outcome, ProcessedOutcome::DurableFailure);
    assert_eq!(processed.ack, AckAction::Term);
}

#[tokio::test]
async fn corrupt_create_with_invalid_delivery_is_poisoned_on_schedule_request() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c01";
    let subject = ScheduleSubject::execution(&key_for_stream(id));
    let delivery = Delivery::nats_event(subject.as_str()).unwrap();

    harness
        .process(&created(id, ScheduleEventStatus::Scheduled, every()), id, 1)
        .await;
    harness.kv.corrupt(&harness.checkpoint_key(id));

    let processed = harness
        .process(
            &created_with_delivery(id, ScheduleEventStatus::Scheduled, every(), delivery),
            id,
            2,
        )
        .await;

    assert_eq!(processed.outcome, ProcessedOutcome::DurableFailure);
    assert_eq!(processed.ack, AckAction::Term);
}

#[tokio::test]
async fn catchup_window_dispatches_due_and_expired_slots_using_the_recorded_time() {
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let limit = chrono::Duration::minutes(10);
    for (late_by, expired) in [
        (chrono::Duration::minutes(7), None),
        (limit, None),
        (limit + chrono::Duration::nanoseconds(1), Some("true")),
    ] {
        let harness = Harness::new();
        let at = now() - late_by;
        let create = crate::CreateSchedule {
            id: schedule_id(id),
            status: ScheduleEventStatus::Scheduled,
            schedule: Schedule::At { at },
            catchup_window: Some(CatchupWindow::new(Duration::from_secs(600)).unwrap()),
            delivery: Delivery::nats_event("agent.run").unwrap(),
            message: message(),
        };
        CommandExecution::new(&harness.event_store, &create)
            .execute()
            .await
            .unwrap();
        harness.process_stream(&harness.event_store.events(id)[0]).await;
        harness.process_stream(&harness.event_store.events(id)[1]).await;
        CommandExecution::new(
            &harness.event_store,
            &crate::RecordScheduleOccurrence::new(schedule_id(id), at, now()),
        )
        .execute()
        .await
        .expect("late slots must still be armed");

        let events = harness.event_store.events(id);
        let result = harness
            .processor
            .process(&events[2], now() + chrono::Duration::days(1))
            .await
            .unwrap();
        assert_eq!(result.outcome, ProcessedOutcome::Published);
        let headers = harness.execution.headers_for("agent.run").unwrap();
        assert_eq!(
            headers
                .get("Trogon-Schedule-Occurrence-Expired")
                .map(|value| value.as_str()),
            expired
        );
        assert_eq!(
            headers.get("Trogon-Schedule-Occurrence-At").unwrap().as_str(),
            at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
        );
    }
}

#[tokio::test]
async fn resuming_an_overdue_one_shot_expires_only_when_completion_is_processed() {
    let harness = Harness::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c20";
    let create = crate::CreateSchedule {
        catchup_window: None,
        id: schedule_id(id),
        status: ScheduleEventStatus::Paused,
        schedule: Schedule::At {
            at: now() - chrono::Duration::hours(1),
        },
        delivery: Delivery::nats_event("agent.run").unwrap(),
        message: message(),
    };
    CommandExecution::new(&harness.event_store, &create)
        .execute()
        .await
        .unwrap();
    harness.process_stream(&harness.event_store.events(id)[0]).await;
    CommandExecution::new(&harness.event_store, &crate::ResumeSchedule::new(schedule_id(id)))
        .execute()
        .await
        .unwrap();
    let resumed = harness.process_stream(&harness.event_store.events(id)[1]).await;
    assert_eq!(resumed.outcome, ProcessedOutcome::Published);
    let events = harness.event_store.events(id);
    assert_eq!(events.len(), 3);
    assert_eq!(
        harness.process_stream(&events[2]).await.outcome,
        ProcessedOutcome::Expired
    );
    assert_eq!(harness.execution.scheduled_count(harness.subject(id).as_str()), 0);
    assert_eq!(harness.execution.scheduled_count("agent.run"), 0);
}

#[tokio::test]
async fn catchup_window_recovers_delayed_creation_without_synthesizing_earlier_slots() {
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c15";
    let due = now() + chrono::Duration::minutes(1);
    let processing = now() + chrono::Duration::minutes(12);
    for schedule in [
        Schedule::every(Duration::from_secs(60)).unwrap(),
        Schedule::cron("0 1 * * * *", None).unwrap(),
        Schedule::rrule("2026-06-04T00:01:00Z", "FREQ=DAILY;COUNT=1", None).unwrap(),
    ] {
        let harness = Harness::new();
        let create = crate::CreateSchedule {
            id: schedule_id(id),
            status: ScheduleEventStatus::Scheduled,
            schedule,
            catchup_window: Some(CatchupWindow::new(Duration::from_secs(600)).unwrap()),
            delivery: Delivery::nats_event("agent.run").unwrap(),
            message: message(),
        };
        CommandExecution::new(&harness.event_store, &create)
            .execute()
            .await
            .unwrap();
        let created = harness.event_store.events(id);
        harness.processor.process(&created[0], processing).await.unwrap();
        harness.process_stream(&harness.event_store.events(id)[1]).await;
        CommandExecution::new(
            &harness.event_store,
            &crate::RecordScheduleOccurrence::new(schedule_id(id), due, processing),
        )
        .execute()
        .await
        .expect("slot after creation was missed while the processor was down");
        let events = harness.event_store.events(id);
        harness.process_stream(&events[2]).await;
        let headers = harness.execution.headers_for("agent.run").unwrap();
        assert_eq!(
            headers.get("Trogon-Schedule-Occurrence-Expired").unwrap().as_str(),
            "true"
        );
    }
}
