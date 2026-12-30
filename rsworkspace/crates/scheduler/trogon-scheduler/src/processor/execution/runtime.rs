use std::{sync::Arc, time::Duration};

use async_nats::jetstream::{
    self,
    consumer::{self, PullConsumer, pull},
    kv,
    message::StreamMessage,
    stream,
};
use chrono::Utc;
use futures::StreamExt;
use trogon_decider_nats::{ensure_bucket, ensure_stream, record_stream_message};
use trogon_decider_runtime::StreamEvent;

use super::wakeup::{
    DurableRRuleWakeupProcessor, DurableWakeupError,
    journal::{JetStreamWakeupJournal, WakeupJournalError},
    rrule_wakeup_consumer_config,
};
use super::worker::{
    DeliveredMessage, DispatcherConfig, DispatcherHandle, DispatcherStoppedError, JetStreamDeliveredMessage,
    ProcessedOutcome, ScheduleProcessor, SchedulingSupportError, dispatcher::dispatcher,
    scheduler_execution_consumer_config, verify_message_scheduling_support,
};
use crate::{
    Store,
    constants::{EVENTS_SUBJECT_PREFIX, EXECUTION_SUBJECT_PREFIX, SCHEDULE_EXECUTION_STREAM, SCHEDULE_STATE_BUCKET},
    store::EventStore,
};

// The wakeup recorder is composed here rather than on `Store` so the store
// module stays independent of the processor modules that consume it.
impl Store {
    pub async fn durable_wakeup_processor(
        &self,
    ) -> Result<DurableRRuleWakeupProcessor<EventStore, JetStreamWakeupJournal>, WakeupJournalError> {
        let journal = JetStreamWakeupJournal::open(self.event_store.as_jetstream()).await?;
        Ok(DurableRRuleWakeupProcessor::new(self.event_store.clone(), journal))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ExecutionRuntimeError {
    #[error(transparent)]
    Stream(#[from] trogon_decider_nats::EnsureStreamError),
    #[error(transparent)]
    Bucket(#[from] trogon_decider_nats::EnsureBucketError),
    #[error(transparent)]
    Scheduling(#[from] SchedulingSupportError),
    #[error("execution stream requires direct reads, purge and durable storage without eviction")]
    InvalidExecutionStream,
    #[error("scheduler checkpoints require durable storage without eviction")]
    InvalidCheckpoints,
    #[error(transparent)]
    Journal(#[from] WakeupJournalError),
    #[error("failed to establish scheduler consumer: {0}")]
    Consumer(#[from] stream::ConsumerCreateStrictError),
    #[error("failed to open scheduler pull stream: {0}")]
    Pull(#[from] consumer::StreamError),
    #[error("scheduler consumer failed: {0}")]
    Receive(#[from] pull::MessagesError),
    #[error("scheduler execution authority is no longer current")]
    AuthorityLost,
    #[error("scheduler consumer stopped")]
    Closed,
    #[error("invalid scheduler event subject")]
    InvalidSubject,
    #[error("failed to read scheduler delivery metadata: {0}")]
    Metadata(#[source] async_nats::Error),
    #[error("invalid scheduler event envelope: {0}")]
    Envelope(#[from] trogon_decider_nats::StreamStoreError),
    #[error(transparent)]
    Dispatcher(#[from] DispatcherStoppedError),
    #[error(transparent)]
    Wakeup(#[from] DurableWakeupError),
    #[error("failed to settle scheduler wakeup: {0}")]
    Settlement(String),
}

/// Owns the durable event and wakeup consumers for one active scheduler.
pub struct ExecutionRuntime {
    events: PullConsumer,
    wakeups: PullConsumer,
    processor: ScheduleProcessor<jetstream::Context, stream::Stream, kv::Store, EventStore>,
    recorder: DurableRRuleWakeupProcessor<EventStore, JetStreamWakeupJournal>,
}

impl ExecutionRuntime {
    /// Call after obtaining exclusive ownership of the scheduler store.
    pub async fn provision(client: async_nats::Client, store: &Store) -> Result<Self, ExecutionRuntimeError> {
        let js = store.event_store.as_jetstream();
        let execution = ensure_stream(
            js,
            stream::Config {
                name: SCHEDULE_EXECUTION_STREAM.into(),
                subjects: vec![format!("{EXECUTION_SUBJECT_PREFIX}.>")],
                allow_message_schedules: true,
                allow_direct: true,
                ..Default::default()
            },
        )
        .await?;
        let config = &execution.cached_info().config;
        verify_message_scheduling_support(&client.server_info().version, config)?;
        if !config.allow_direct || config.deny_purge || config.max_messages_per_subject >= 0 || !durable(config) {
            return Err(ExecutionRuntimeError::InvalidExecutionStream);
        }
        let checkpoints = ensure_bucket(
            js,
            kv::Config {
                bucket: SCHEDULE_STATE_BUCKET.into(),
                history: 1,
                ..Default::default()
            },
        )
        .await?;
        if !durable(&checkpoints.stream.cached_info().config) {
            return Err(ExecutionRuntimeError::InvalidCheckpoints);
        }
        let events = store
            .event_store
            .events_stream()
            .create_consumer_strict(scheduler_execution_consumer_config())
            .await?;
        let wakeups = execution.create_consumer_strict(rrule_wakeup_consumer_config()).await?;
        let recorder = store.durable_wakeup_processor().await?;
        let processor = ScheduleProcessor::from_jetstream(
            js.clone(),
            execution,
            checkpoints,
            store.event_store.clone(),
            Arc::default(),
        )
        .ordered();
        Ok(Self {
            events,
            wakeups,
            processor,
            recorder,
        })
    }

    /// Dropping this future cancels all lanes and leaves unsettled deliveries on their durables.
    pub async fn run(self) -> Result<(), ExecutionRuntimeError> {
        self.run_with_authority(|| async { true }).await
    }

    /// Check the active release before admitting each recorded event and wakeup.
    /// Loss of authority leaves the delivery on its durable consumer for recovery.
    pub async fn run_with_authority<F, Fut>(self, authorized: F) -> Result<(), ExecutionRuntimeError>
    where
        F: Fn() -> Fut + Send + Sync,
        Fut: Future<Output = bool> + Send,
    {
        let (dispatch, lanes, mut reports) = dispatcher(
            Arc::new(self.processor),
            Arc::new(Utc::now),
            DispatcherConfig::default(),
        );
        tokio::select! {
            result = handle_events(self.events, dispatch, &authorized) => result,
            result = handle_wakeups(self.wakeups, self.recorder, &authorized) => result,
            () = lanes => Err(DispatcherStoppedError.into()),
            () = async {
                while let Some(report) = reports.recv().await {
                    match report.result {
                        Err(error) => tracing::warn!(position = %report.stream_position, %error, "scheduler event processing or settlement failed"),
                        Ok(ProcessedOutcome::DurableFailure) => tracing::error!(position = %report.stream_position, "scheduler event recorded a durable failure"),
                        Ok(_) => {}
                    }
                }
            } => Err(DispatcherStoppedError.into()),
        }
    }
}

fn durable(config: &stream::Config) -> bool {
    config.storage == stream::StorageType::File
        && config.retention == stream::RetentionPolicy::Limits
        && config.max_age.is_zero()
        && config.max_messages < 0
        && config.max_bytes < 0
        && !config.sealed
}

async fn messages(consumer: PullConsumer) -> Result<pull::Stream, consumer::StreamError> {
    consumer
        .stream()
        .max_messages_per_batch(32)
        .expires(Duration::from_secs(5))
        .heartbeat(Duration::from_secs(2))
        .messages()
        .await
}

async fn handle_events<Fut: Future<Output = bool>>(
    consumer: PullConsumer,
    dispatcher: DispatcherHandle<JetStreamDeliveredMessage>,
    authorized: impl Fn() -> Fut,
) -> Result<(), ExecutionRuntimeError> {
    let mut messages = messages(consumer).await?;
    while let Some(message) = messages.next().await {
        let message = message?;
        if !authorized().await {
            return Err(ExecutionRuntimeError::AuthorityLost);
        }
        let event = decode_event(&message)?;
        dispatcher
            .submit(event, JetStreamDeliveredMessage::new(message))
            .await?;
    }
    Err(ExecutionRuntimeError::Closed)
}

fn decode_event(message: &jetstream::Message) -> Result<StreamEvent, ExecutionRuntimeError> {
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        expect(
            redundant_error_mapping,
            reason = "async_nats::Error is a boxed dyn Error. Only message.info() failures describe delivery metadata"
        )
    )]
    let info = message.info().map_err(ExecutionRuntimeError::Metadata)?;
    let id = message
        .subject
        .strip_prefix(EVENTS_SUBJECT_PREFIX)
        .ok_or(ExecutionRuntimeError::InvalidSubject)?;
    let envelope = StreamMessage {
        subject: message.subject.clone(),
        sequence: info.stream_sequence,
        headers: message.headers.clone().unwrap_or_default(),
        payload: message.payload.clone(),
        time: info.published,
    };
    Ok(record_stream_message(envelope, id)?)
}

async fn handle_wakeups<Fut: Future<Output = bool>>(
    consumer: PullConsumer,
    recorder: DurableRRuleWakeupProcessor<EventStore, JetStreamWakeupJournal>,
    authorized: impl Fn() -> Fut,
) -> Result<(), ExecutionRuntimeError> {
    let mut messages = messages(consumer).await?;
    while let Some(message) = messages.next().await {
        let message = message?;
        if !authorized().await {
            return Err(ExecutionRuntimeError::AuthorityLost);
        }
        let result = recorder.process(message.subject.as_str(), &message.payload).await;
        match result {
            Ok(_) => JetStreamDeliveredMessage::new(message).ack().await,
            Err(DurableWakeupError::RequiresReview(cause)) => {
                tracing::error!(
                    subject = %message.subject,
                    sequence = message.info().ok().map(|info| info.stream_sequence),
                    %cause,
                    "scheduler wakeup requires manual review"
                );
                JetStreamDeliveredMessage::new(message).term().await
            }
            Err(error) if error.is_transient() => JetStreamDeliveredMessage::new(message).retry().await,
            Err(error) => return Err(error.into()),
        }
        .map_err(ExecutionRuntimeError::Settlement)?;
    }
    Err(ExecutionRuntimeError::Closed)
}
