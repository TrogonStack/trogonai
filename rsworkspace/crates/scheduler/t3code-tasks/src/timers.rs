//! Keeps `t3code-scheduler` holding each task's timer.
//!
//! A task event is only a signal: the processor reads the task as it stands and
//! converges the scheduler on it, so redelivery and reordering are harmless.
//! Command ids are derived from the task's revisions, which makes a repeated
//! convergence send the same commands.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_nats::jetstream::{self, AckKind, consumer, stream};
use async_nats::{Client, HeaderMap, Request};
use buffa::{Message as _, MessageField, MessageName};
use buffa_types::google::protobuf::Any;
use futures::StreamExt as _;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_nats_server::constants::{
    CONTENT_TYPE_HEADER, NATS_SERVICE_ERROR_CODE_HEADER, PROTOBUF_CONTENT_TYPE,
};
use trogon_decider_nats_server::find_detail;
use trogon_decider_runtime::{
    CommandError, CommandExecution, DecisionError, SnapshotCadence, Snapshots, TokioSnapshotTaskScheduler,
};
use trogon_scheduler::commands::domain::ScheduleId;
use trogonai_base_proto::convert::duration_from_std;
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_base_proto::trogon::content::v1alpha1::Content;
use trogonai_base_proto::trogonai::decider::v1::DecideRequest;
use trogonai_scheduler_proto::v1 as schedules;
use trogonai_t3code_tasks_proto::TaskEventCase;
use uuid::Uuid;

use crate::command_host::{OwnerOnly, conflict_retries};
use crate::commands::domain::{TaskStreamId, Trigger};
use crate::commands::state::{TaskStateView, TaskTerminalReason};
use crate::commands::{RecordTimerStatus, TaskRefusalError, TimerOutcome};
use crate::constants::{
    CATCHUP_WINDOW, DUE_CONTENT_TYPE, IO_TIMEOUT, SCHEDULER_ERROR_DOMAIN, TIMER_ACK_WAIT, TIMER_CONCURRENCY,
    TIMER_MAX_ACK_PENDING, TIMER_MAX_BACKOFF, TIMER_MIN_BACKOFF, TIMERS_CONSUMER,
};
use crate::projection::{Tasks, decode_recorded, row_state};
use crate::store::EventStore;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum TimerError {
    #[error("failed to create the timer consumer: {0}")]
    Consumer(#[source] BoxError),
    #[error("failed to receive task events: {0}")]
    Messages(#[source] BoxError),
    #[error("the task event consumer closed")]
    Closed,
}

/// Why one convergence did not finish.
#[derive(Debug, thiserror::Error)]
enum ConvergenceError {
    /// Worth trying again: the event stays unacknowledged.
    #[error("{0}")]
    Transient(#[source] BoxError),
    /// The scheduler will answer the same way every time.
    #[error("scheduler refused the timer: {reason}")]
    Refused { reason: String },
}

fn transient(error: impl Into<BoxError>) -> ConvergenceError {
    ConvergenceError::Transient(error.into())
}

#[derive(Clone)]
struct Processor {
    client: Client,
    store: EventStore,
    tasks: Tasks,
    /// Two convergences of one task must not interleave.
    locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

pub struct Timers {
    messages: consumer::pull::Stream,
    processor: Processor,
}

impl Timers {
    pub async fn subscribe(
        client: Client,
        events: &stream::Stream,
        store: EventStore,
        tasks: Tasks,
    ) -> Result<Self, TimerError> {
        let consumer = events
            .get_or_create_consumer(
                TIMERS_CONSUMER,
                consumer::pull::Config {
                    durable_name: Some(TIMERS_CONSUMER.to_owned()),
                    ack_policy: consumer::AckPolicy::Explicit,
                    deliver_policy: consumer::DeliverPolicy::All,
                    ack_wait: TIMER_ACK_WAIT,
                    max_ack_pending: TIMER_MAX_ACK_PENDING,
                    max_deliver: -1,
                    ..Default::default()
                },
            )
            .await
            .map_err(|error| TimerError::Consumer(error.into()))?;
        let messages = consumer
            .messages()
            .await
            .map_err(|error| TimerError::Consumer(error.into()))?;
        Ok(Self {
            messages,
            processor: Processor {
                client,
                store,
                tasks,
                locks: Arc::default(),
            },
        })
    }

    pub async fn serve(mut self) -> Result<(), TimerError> {
        let limit = Arc::new(Semaphore::new(TIMER_CONCURRENCY));
        let mut handlers = JoinSet::new();
        loop {
            let Ok(permit) = Arc::clone(&limit).acquire_owned().await else {
                return Err(TimerError::Closed);
            };
            let message = self
                .messages
                .next()
                .await
                .ok_or(TimerError::Closed)?
                .map_err(|error| TimerError::Messages(error.into()))?;
            let processor = self.processor.clone();
            handlers.spawn(async move {
                processor.handle(message).await;
                drop(permit);
            });
            while handlers.try_join_next().is_some() {}
        }
    }
}

impl Processor {
    async fn handle(&self, message: jetstream::Message) {
        let event_type = message
            .headers
            .as_ref()
            .and_then(|headers| headers.get(TROGON_EVENT_TYPE))
            .map_or("", |value| value.as_str());
        let ack = match decode_recorded(&message.subject, event_type, &message.payload) {
            Err(error) => {
                tracing::error!(%error, subject = %message.subject, "discarding an unreadable task event");
                AckKind::Term
            }
            Ok((key, event)) => match self.react(&key, event.event.as_ref()).await {
                Ok(()) => AckKind::Ack,
                Err(error) => {
                    let delivered = message.info().map_or(1, |info| info.delivered);
                    let delay = backoff(delivered);
                    tracing::warn!(%error, task = %key, retry_in = ?delay, "could not converge the task timer");
                    AckKind::Nak(Some(delay))
                }
            },
        };
        if let Err(error) = message.ack_with(ack).await {
            tracing::warn!(%error, "could not acknowledge a task event");
        }
    }

    async fn react(&self, key: &TaskStreamId, event: Option<&TaskEventCase>) -> Result<(), ConvergenceError> {
        let touches_timer = match event {
            Some(
                TaskEventCase::TaskCreated(_)
                | TaskEventCase::TaskEnabled(_)
                | TaskEventCase::TaskDisabled(_)
                | TaskEventCase::TaskRemoved(_),
            ) => true,
            Some(TaskEventCase::TaskUpdated(updated)) => updated.timing_changed,
            _ => false,
        };
        let lock = self.lock(key);
        let result = async {
            let _guard = lock.lock().await;
            let row = self.tasks.refresh(key).await.map_err(transient)?;
            if touches_timer {
                self.converge(key, &row_state(row).map_err(transient)?).await
            } else {
                Ok(())
            }
        }
        .await;
        self.unlock(key, lock);
        result
    }

    fn lock(&self, key: &TaskStreamId) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(locks.entry(key.to_string()).or_default())
    }

    fn unlock(&self, key: &TaskStreamId, lock: Arc<tokio::sync::Mutex<()>>) {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        drop(lock);
        if locks.get(key.as_ref()).is_some_and(|lock| Arc::strong_count(lock) == 1) {
            locks.remove(key.as_ref());
        }
    }

    async fn converge(&self, key: &TaskStreamId, state: &TaskStateView) -> Result<(), ConvergenceError> {
        let revision = state.timer_revision();
        if state.is_removed() {
            return match self
                .remove_timers(key, state.settled_timer_revision(), revision + 1)
                .await
            {
                // A removed task has no status to show a refusal on, and its timer would keep
                // firing, so keep trying.
                Err(ConvergenceError::Refused { reason }) => {
                    Err(transient(format!("scheduler refused to remove the timer: {reason}")))
                }
                outcome => outcome,
            };
        }
        if !state.is_present() {
            return Ok(());
        }
        let outcome = match self.arm(key, state).await {
            Ok(()) => TimerOutcome::Armed,
            Err(ConvergenceError::Refused { reason }) => {
                tracing::error!(task = %key, %reason, "the scheduler rejected a task timer");
                TimerOutcome::Rejected(reason)
            }
            Err(failure) => return Err(failure),
        };
        self.record(key, revision, outcome).await
    }

    async fn remove_timers(&self, key: &TaskStreamId, from: u64, until: u64) -> Result<(), ConvergenceError> {
        for revision in from.max(1)..until {
            let schedule_id = key.schedule_id(revision);
            let remove = schedules::RemoveSchedule {
                schedule_id: schedule_id.to_string(),
            };
            self.command(
                key,
                &schedule_id,
                "remove",
                &remove,
                &["SCHEDULE_NOT_FOUND", "SCHEDULE_DELETED"],
            )
            .await?;
        }
        Ok(())
    }

    /// Replaces earlier timers, then brings the current one to the task's
    /// enabled state.
    async fn arm(&self, key: &TaskStreamId, state: &TaskStateView) -> Result<(), ConvergenceError> {
        let revision = state.timer_revision();
        let schedule_id = key.schedule_id(revision);
        if !state.timer_is_armed() {
            self.remove_timers(key, state.settled_timer_revision(), revision)
                .await?;
            let create = create_schedule(key, &schedule_id, state)?;
            let action = if state.enabled() { "create" } else { "create-paused" };
            self.command(key, &schedule_id, action, &create, &["SCHEDULE_ALREADY_EXISTS"])
                .await?;
        }
        let toggles = state.enablement_revision();
        if toggles == 0 {
            return Ok(());
        }
        if state.enabled() {
            let resume = schedules::ResumeSchedule {
                schedule_id: schedule_id.to_string(),
            };
            self.command(
                key,
                &schedule_id,
                &format!("resume-{toggles}"),
                &resume,
                &["SCHEDULE_ALREADY_ACTIVE", "SCHEDULE_ALREADY_COMPLETED"],
            )
            .await
        } else {
            let pause = schedules::PauseSchedule {
                schedule_id: schedule_id.to_string(),
            };
            self.command(
                key,
                &schedule_id,
                &format!("pause-{toggles}"),
                &pause,
                &["SCHEDULE_ALREADY_PAUSED"],
            )
            .await
        }
    }

    /// Sends one scheduler command as the owner. `done` names the refusals that
    /// mean the scheduler already holds what was asked for.
    async fn command<M: buffa::Message + MessageName>(
        &self,
        key: &TaskStreamId,
        schedule_id: &ScheduleId,
        action: &str,
        command: &M,
        done: &[&str],
    ) -> Result<(), ConvergenceError> {
        let request = DecideRequest {
            command: MessageField::some(Any::pack(command, M::TYPE_URL)),
            command_id: Some(command_id(schedule_id, action).to_string()),
            ..Default::default()
        };
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE);
        let reply = self
            .client
            .send_request(
                key.scheduler_subject(),
                Request::new()
                    .headers(headers)
                    .payload(request.encode_to_vec().into())
                    .timeout(Some(IO_TIMEOUT)),
            )
            .await
            .map_err(transient)?;
        if reply
            .headers
            .as_ref()
            .and_then(|headers| headers.get(NATS_SERVICE_ERROR_CODE_HEADER))
            .is_none()
        {
            return Ok(());
        }
        let status = Status::decode_from_slice(&reply.payload).map_err(transient)?;
        let info = find_detail::<ErrorInfo>(&status);
        if let Some(info) = &info
            && info.domain == SCHEDULER_ERROR_DOMAIN
            && done.contains(&info.reason.as_str())
        {
            return Ok(());
        }
        let reason = info.map_or_else(|| format!("CODE_{}", status.code), |info| info.reason);
        let permanent = [
            Code::INVALID_ARGUMENT,
            Code::PERMISSION_DENIED,
            Code::UNAUTHENTICATED,
            Code::UNIMPLEMENTED,
            Code::FAILED_PRECONDITION,
            Code::NOT_FOUND,
            Code::ALREADY_EXISTS,
        ]
        .into_iter()
        .any(|code| code as i32 == status.code);
        Err(if permanent {
            ConvergenceError::Refused { reason }
        } else {
            transient(format!("scheduler answered {reason}"))
        })
    }

    /// Records the timer status on the task. The resulting event does not touch
    /// the timer, so this cannot feed back.
    async fn record(
        &self,
        key: &TaskStreamId,
        timer_revision: u64,
        outcome: TimerOutcome,
    ) -> Result<(), ConvergenceError> {
        let command = RecordTimerStatus {
            stream: key.clone(),
            timer_revision,
            outcome,
        };
        let mut execution = CommandExecution::new(&self.store, &command)
            .with_snapshot(Snapshots::new(&self.tasks, SnapshotCadence::Never))
            .with_task_runtime(TokioSnapshotTaskScheduler)
            .with_principal(key.owner().clone())
            .with_authorizer(OwnerOnly);
        if let Some(limit) = conflict_retries() {
            execution = execution.with_conflict_retry(limit);
        }
        match execution.execute().await {
            Ok(_) => self.tasks.refresh(key).await.map(drop).map_err(transient),
            // The task moved on; the event that moved it converges again.
            Err(CommandError::Decision(
                DecisionError::Rejected(TaskRefusalError::Unchanged)
                | DecisionError::Terminal {
                    reason: TaskTerminalReason::Removed,
                    ..
                },
            )) => Ok(()),
            Err(error) => Err(transient(error.to_string())),
        }
    }
}

fn command_id(schedule_id: &ScheduleId, action: &str) -> Uuid {
    let digest = Sha256::new()
        .chain_update(schedule_id.as_uuid().as_bytes())
        .chain_update(action)
        .finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

fn backoff(delivered: i64) -> Duration {
    let doubling = u32::try_from(delivered.saturating_sub(1)).unwrap_or_default().min(16);
    TIMER_MIN_BACKOFF.saturating_mul(1 << doubling).min(TIMER_MAX_BACKOFF)
}

fn create_schedule(
    key: &TaskStreamId,
    schedule_id: &ScheduleId,
    state: &TaskStateView,
) -> Result<schedules::CreateSchedule, ConvergenceError> {
    let trigger = state.trigger().ok_or_else(|| ConvergenceError::Refused {
        reason: "TASK_TIMING_INVALID".to_owned(),
    })?;
    let status: schedules::__buffa::oneof::schedule_status::Kind = if state.enabled() {
        schedules::schedule_status::Scheduled {}.into()
    } else {
        schedules::schedule_status::Paused {}.into()
    };
    let payload = format!(r#"{{"scheduleId":"{schedule_id}"}}"#);
    Ok(schedules::CreateSchedule {
        schedule_id: schedule_id.to_string(),
        status: MessageField::some(schedules::ScheduleStatus { kind: Some(status) }),
        schedule: MessageField::some(schedules::Schedule {
            kind: Some(schedule_kind(trigger)?),
            catchup_window: MessageField::some(duration_from_std(CATCHUP_WINDOW).map_err(transient)?),
        }),
        delivery: MessageField::some(schedules::Delivery {
            kind: Some(
                schedules::delivery::NatsMessage {
                    subject: key.due_subject(),
                    ..Default::default()
                }
                .into(),
            ),
        }),
        message: MessageField::some(schedules::Message {
            content: MessageField::some(Content {
                content_type: DUE_CONTENT_TYPE.to_owned(),
                data: payload.into_bytes(),
            }),
            ..Default::default()
        }),
    })
}

fn schedule_kind(trigger: &Trigger) -> Result<trogonai_scheduler_proto::ScheduleKind, ConvergenceError> {
    Ok(match trigger {
        Trigger::Interval { every, starts_at } => schedules::schedule::Every {
            every: MessageField::some(duration_from_std(*every).map_err(transient)?),
            starts_at: MessageField::some(starts_at.to_proto()),
        }
        .into(),
        Trigger::FixedTime {
            hour,
            minute,
            weekdays,
            time_zone,
        } => {
            // The scheduler's cron numbers Sunday 1, the task contract 0.
            let days = if weekdays.is_empty() {
                "*".to_owned()
            } else {
                weekdays
                    .iter()
                    .map(|day| (day + 1).to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            schedules::schedule::Cron {
                expr: format!("0 {minute} {hour} * * {days}"),
                timezone: MessageField::some(trogonai_base_proto::google::r#type::TimeZone {
                    id: time_zone.name().to_owned(),
                    ..Default::default()
                }),
            }
            .into()
        }
        Trigger::Once { run_at } => schedules::schedule::At {
            at: MessageField::some(run_at.to_proto()),
        }
        .into(),
    })
}
