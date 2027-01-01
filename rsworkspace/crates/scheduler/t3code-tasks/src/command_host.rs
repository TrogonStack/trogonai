//! Task commands over core NATS request/reply (ADR#0057, ADR#0082), with the
//! same wire behaviour as the scheduler's command host: a `DecideRequest` on
//! `t3code.tasks.v1.{kind}.{id}.DeciderService.Decide`, answered by a
//! `DecideResponse` or a `google.rpc.Status`.
//!
//! A `command_id` reused with the same command bytes and expected revision
//! returns the original acceptance, while it is among the task's newest
//! accepted commands.

use std::num::NonZeroU32;

use async_nats::{Client, HeaderMap, Message, Subject, Subscriber, client::PublishErrorKind};
use buffa::{Message as _, MessageField, MessageName};
use buffa_types::google::protobuf::Any;
use futures::{StreamExt as _, TryStreamExt as _};
use sha2::{Digest, Sha256};
use trogon_decider_nats_server::constants::{
    CONTENT_TYPE_HEADER, NATS_SERVICE_ERROR_CODE_HEADER, NATS_SERVICE_ERROR_HEADER, PROTOBUF_CONTENT_TYPE,
    TYPE_URL_PREFIX,
};
use trogon_decider_nats_server::{
    CommandEndpoint, CommandEndpointError, CommandRequest, FaultClass, SubjectPrefix, TenantPosition, status,
};
use trogon_decider_runtime::{
    AdmissionError, AppendFailure, AuthorizationDeniedError, CommandAuthorizer, CommandError, CommandExecution,
    CommandId, CommandPrincipal, ConflictRetryLimit, Decider, DecisionError, EventEncode, EventId, EventType, Headers,
    SnapshotCadence, Snapshots, StoreError, StreamAppend, StreamPosition, TokioSnapshotTaskScheduler,
};
use trogonai_base_proto::google::rpc::Status;
use trogonai_base_proto::trogonai::decider::v1::{DecideResponse, DecidedEvent};
use trogonai_t3code_tasks_proto::{StartTaskRunSource, v1alpha1 as wire};
use uuid::Uuid;

use crate::commands::domain::{
    Instant, Occurrence, RunError, RunId, TaskDefinition, TaskId, TaskKey, TaskStreamId, ThreadId,
};
use crate::commands::state::{TaskStateView, TaskTerminalReason};
use crate::commands::{
    BindTaskThread, CreateTask, DisableTask, EnableTask, FinishTaskRun, RemoveTask, RunSource, SkipTaskOccurrence,
    StartTaskRun, TaskRefusalError, UpdateTask,
};
use crate::constants::{
    COMMAND_CONCURRENCY, CONFLICT_RETRIES, ERROR_DOMAIN, FINGERPRINT_HEADER, MAX_STATUS_MESSAGE_BYTES, PREFIX,
    QUEUE_GROUP,
};
use crate::projection::Tasks;
use crate::reply_subject::safe_reply;
use crate::store::EventStore;

#[derive(Debug, thiserror::Error)]
pub enum CommandHostError {
    #[error(transparent)]
    Prefix(#[from] trogon_nats::SubjectTokenViolationError),
    #[error(transparent)]
    Endpoint(#[from] CommandEndpointError),
    #[error("failed to subscribe to task commands: {0}")]
    Subscribe(#[from] async_nats::SubscribeError),
    #[error("failed to answer task command: {0}")]
    Publish(#[from] async_nats::PublishError),
}

/// A command acts only in the namespace of the principal that sent it.
pub(crate) struct OwnerOnly;

pub(crate) trait TaskCommand: Decider<StreamId = TaskStreamId> {
    fn key(&self) -> &TaskStreamId;
}

macro_rules! task_commands {
    ($($command:ty),+) => {
        $(impl TaskCommand for $command {
            fn key(&self) -> &TaskStreamId {
                &self.stream
            }
        })+
    };
}

task_commands!(
    CreateTask,
    UpdateTask,
    EnableTask,
    DisableTask,
    RemoveTask,
    BindTaskThread,
    StartTaskRun,
    FinishTaskRun,
    SkipTaskOccurrence,
    crate::commands::RecordTimerStatus
);

impl<C: TaskCommand> CommandAuthorizer<C> for OwnerOnly {
    fn authorize(&self, principal: &CommandPrincipal, command: &C) -> Result<(), AuthorizationDeniedError> {
        if command.key().owner() == principal {
            Ok(())
        } else {
            Err(AuthorizationDeniedError::new("task access denied"))
        }
    }
}

pub(crate) fn conflict_retries() -> Option<ConflictRetryLimit> {
    NonZeroU32::new(CONFLICT_RETRIES).map(ConflictRetryLimit::new)
}

fn invalid(error: impl std::error::Error) -> Status {
    status::faulted(FaultClass::InvalidRequest, &error)
}

fn internal(error: impl std::error::Error) -> Status {
    status::faulted(FaultClass::Internal, &error)
}

fn unavailable(error: impl std::error::Error) -> Status {
    status::faulted(FaultClass::Storage, &error)
}

fn refused(refusal: TaskRefusalError) -> Status {
    status::rejected(ERROR_DOMAIN, refusal.reason_code(), refusal.to_string(), &[])
}

fn decode<M: buffa::Message>(value: &[u8]) -> Result<M, Status> {
    M::decode_from_slice(value).map_err(invalid)
}

macro_rules! is_command {
    ($kind:expr, $message:ty) => {
        $kind == <$message as MessageName>::TYPE_URL
    };
}

#[derive(Clone)]
struct Handler {
    endpoint: CommandEndpoint,
    store: EventStore,
    tasks: Tasks,
}

pub struct TaskCommandHost {
    client: Client,
    messages: Subscriber,
    handler: Handler,
}

impl TaskCommandHost {
    pub async fn subscribe(client: Client, store: EventStore, tasks: Tasks) -> Result<Self, CommandHostError> {
        let endpoint = CommandEndpoint::new(SubjectPrefix::new(PREFIX)?, TenantPosition::Absent)?;
        let messages = client
            .queue_subscribe(endpoint.subscription().to_owned(), QUEUE_GROUP.into())
            .await?;
        Ok(Self {
            client,
            messages,
            handler: Handler { endpoint, store, tasks },
        })
    }

    pub async fn serve(self) -> Result<(), CommandHostError> {
        let Self {
            client,
            messages,
            handler,
        } = self;
        messages
            .map(Ok)
            .try_for_each_concurrent(COMMAND_CONCURRENCY, |message| answer(&client, &handler, message))
            .await
    }
}

async fn answer(client: &Client, handler: &Handler, message: Message) -> Result<(), CommandHostError> {
    let Some(reply) = safe_reply(message.reply) else {
        return Ok(());
    };
    let result = handler
        .decide(message.subject.as_str(), &message.payload, message.headers.as_ref())
        .await;
    if let Err(error) = publish(client, reply.clone(), result).await {
        // One oversized reply must not stop the host for every owner.
        if error.kind() != PublishErrorKind::MaxPayloadExceeded {
            return Err(error.into());
        }
        let too_large = std::io::Error::other("task command reply exceeds the NATS payload limit");
        publish(client, reply, Err(internal(too_large))).await?;
    }
    Ok(())
}

async fn publish(
    client: &Client,
    reply: Subject,
    result: Result<DecideResponse, Status>,
) -> Result<(), async_nats::PublishError> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE);
    let body = match result {
        Ok(response) => response.encode_to_vec(),
        Err(mut status) => {
            status.message.retain(|c| !c.is_control());
            let end = status.message.floor_char_boundary(MAX_STATUS_MESSAGE_BYTES);
            status.message.truncate(end);
            headers.insert(NATS_SERVICE_ERROR_CODE_HEADER, status.code.to_string());
            headers.insert(NATS_SERVICE_ERROR_HEADER, status.message.clone());
            status.encode_to_vec()
        }
    };
    client.publish_with_headers(reply, headers, body.into()).await
}

impl Handler {
    async fn decide(
        &self,
        subject: &str,
        payload: &[u8],
        headers: Option<&HeaderMap>,
    ) -> Result<DecideResponse, Status> {
        let principal = self
            .endpoint
            .derive_principal(subject)
            .map_err(|error| status::unauthenticated(&error))?;
        let input = CommandRequest::parse(payload, headers).map_err(invalid)?;
        let value: &[u8] = &input.command().payload;
        let trace = ["traceparent", "tracestate"]
            .into_iter()
            .filter_map(|name| headers?.get(name).map(|value| (name, value.as_str())));
        let metadata = Headers::from_entries(trace).map_err(invalid)?;
        let stream = |task_id: &str| {
            TaskId::parse(task_id)
                .map(|task| TaskStreamId::new(principal.clone(), task))
                .map_err(invalid)
        };
        let kind = input.command().type_.as_str();
        if is_command!(kind, wire::CreateTask) {
            let message: wire::CreateTask = decode(value)?;
            let key = TaskKey::parse(&message.task_key).map_err(invalid)?;
            let command = CreateTask {
                stream: TaskStreamId::new(principal.clone(), key.task_id()),
                key,
                definition: TaskDefinition::try_from(message.definition.as_option()).map_err(invalid)?,
                enabled: message.enabled,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else if is_command!(kind, wire::UpdateTask) {
            let message: wire::UpdateTask = decode(value)?;
            let command = UpdateTask {
                stream: stream(&message.task_id)?,
                definition: TaskDefinition::try_from(message.definition.as_option()).map_err(invalid)?,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else if is_command!(kind, wire::EnableTask) {
            let message: wire::EnableTask = decode(value)?;
            let command = EnableTask {
                stream: stream(&message.task_id)?,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else if is_command!(kind, wire::DisableTask) {
            let message: wire::DisableTask = decode(value)?;
            let command = DisableTask {
                stream: stream(&message.task_id)?,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else if is_command!(kind, wire::RemoveTask) {
            let message: wire::RemoveTask = decode(value)?;
            let command = RemoveTask {
                stream: stream(&message.task_id)?,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else if is_command!(kind, wire::BindTaskThread) {
            let message: wire::BindTaskThread = decode(value)?;
            let command = BindTaskThread {
                stream: stream(&message.task_id)?,
                thread_id: ThreadId::parse(&message.thread_id).map_err(invalid)?,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else if is_command!(kind, wire::StartTaskRun) {
            let message: wire::StartTaskRun = decode(value)?;
            let source = match &message.source {
                Some(StartTaskRunSource::Manual(_)) => RunSource::Manual,
                Some(StartTaskRunSource::Occurrence(occurrence)) => {
                    RunSource::Occurrence(Occurrence::try_from(Some(&**occurrence)).map_err(invalid)?)
                }
                None => return Err(invalid(std::io::Error::other("run source is missing"))),
            };
            let command = StartTaskRun {
                stream: stream(&message.task_id)?,
                run_id: RunId::parse(&message.run_id).map_err(invalid)?,
                source,
                started_at: Instant::from_proto(message.started_at.as_option()).map_err(invalid)?,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else if is_command!(kind, wire::FinishTaskRun) {
            let message: wire::FinishTaskRun = decode(value)?;
            let succeeded = match message.outcome.as_known() {
                Some(wire::RunOutcome::RUN_OUTCOME_SUCCEEDED) => true,
                Some(wire::RunOutcome::RUN_OUTCOME_FAILED) => false,
                _ => return Err(invalid(std::io::Error::other("run outcome is unspecified"))),
            };
            let command = FinishTaskRun {
                stream: stream(&message.task_id)?,
                run_id: RunId::parse(&message.run_id).map_err(invalid)?,
                succeeded,
                error: message
                    .error
                    .as_ref()
                    .map(RunError::parse)
                    .transpose()
                    .map_err(invalid)?,
                finished_at: Instant::from_proto(message.finished_at.as_option()).map_err(invalid)?,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else if is_command!(kind, wire::SkipTaskOccurrence) {
            let message: wire::SkipTaskOccurrence = decode(value)?;
            let command = SkipTaskOccurrence {
                stream: stream(&message.task_id)?,
                occurrence: Occurrence::try_from(message.occurrence.as_option()).map_err(invalid)?,
            };
            self.run(&command, principal.clone(), &input, metadata).await
        } else {
            Err(status::faulted(
                FaultClass::Unroutable,
                &std::io::Error::other("unknown task command"),
            ))
        }
    }

    /// The acceptance this command already has, when this is a retry of it.
    async fn accepted(
        &self,
        key: &TaskStreamId,
        command_id: CommandId,
        digest: &str,
    ) -> Result<Option<DecideResponse>, Status> {
        let row = self.tasks.refresh(key).await.map_err(unavailable)?;
        let event_id = command_id.event_id(0).to_string();
        let Some(previous) = row.accepted.iter().find(|accepted| accepted.event_id == event_id) else {
            return Ok(None);
        };
        if previous.fingerprint != digest {
            return Err(invalid(std::io::Error::other(
                "a command_id cannot name two different requests on one task",
            )));
        }
        let record = self
            .tasks
            .recorded(key, previous.stream_position)
            .await
            .map_err(unavailable)?;
        Ok(Some(DecideResponse {
            stream_position: previous.stream_position,
            events: vec![decided(record.event.id, &record.event.r#type, record.event.content)],
        }))
    }

    async fn run<C>(
        &self,
        command: &C,
        principal: CommandPrincipal,
        input: &CommandRequest,
        mut metadata: Headers,
    ) -> Result<DecideResponse, Status>
    where
        C: TaskCommand<State = TaskStateView, Event = wire::TaskEvent, DecideError = TaskRefusalError> + Sync,
    {
        let key = command.key();
        let digest = hex::encode(
            Sha256::new()
                .chain_update(
                    input
                        .expected_revision()
                        .map_or(0, StreamPosition::as_u64)
                        .to_be_bytes(),
                )
                .chain_update(input.command().type_.as_bytes())
                .chain_update([0])
                .chain_update(&input.command().payload)
                .finalize(),
        );
        // A caller's command id is only meaningful within its own task.
        let command_id = input.command_id().map_or_else(
            || CommandId::new(Uuid::now_v7()),
            |id| CommandId::derive(&key.command_namespace(), id.as_uuid().as_bytes()),
        );
        if let Some(previous) = self.accepted(key, command_id, &digest).await? {
            return Ok(previous);
        }
        metadata
            .insert(FINGERPRINT_HEADER.parse().map_err(internal)?, &digest)
            .map_err(internal)?;
        let mut execution = CommandExecution::new(&self.store, command)
            .with_snapshot(Snapshots::new(&self.tasks, SnapshotCadence::Never))
            .with_task_runtime(TokioSnapshotTaskScheduler)
            .with_principal(principal)
            .with_authorizer(OwnerOnly)
            .with_expected_revision(input.expected_revision())
            .with_headers(metadata)
            .with_command_id(command_id);
        if input.expected_revision().is_none()
            && let Some(limit) = conflict_retries()
        {
            execution = execution.with_conflict_retry(limit);
        }
        let result = match execution.execute().await {
            Ok(result) => result,
            // A concurrent retry may have committed between the check and the decision.
            Err(error) => {
                if let Some(previous) = self.accepted(key, command_id, &digest).await? {
                    return Ok(previous);
                }
                return Err(match error {
                    CommandError::Decision(DecisionError::Rejected(refusal)) => refused(refusal),
                    CommandError::Decision(DecisionError::Terminal {
                        reason: TaskTerminalReason::Removed,
                        ..
                    }) => status::rejected(
                        ERROR_DOMAIN,
                        "TASK_REMOVED",
                        "task was removed and its id cannot be reused".to_owned(),
                        &[],
                    ),
                    CommandError::Admission(AdmissionError::Unauthorized(error)) => status::denied(&error),
                    CommandError::Admission(AdmissionError::Overloaded(error)) => status::shed(error),
                    CommandError::Admission(AdmissionError::PreconditionConflict(error)) => {
                        status::faulted(FaultClass::UnsatisfiablePrecondition, &error)
                    }
                    CommandError::Store(StoreError::Append(error))
                        if <EventStore as StreamAppend<TaskStreamId>>::classify_append_failure(&self.store, &error)
                            == AppendFailure::WriteConflict =>
                    {
                        status::faulted(FaultClass::Conflict, &error)
                    }
                    CommandError::Store(StoreError::Append(error)) => unavailable(error),
                    CommandError::Store(StoreError::ReadStream(error)) => unavailable(error),
                    CommandError::Store(StoreError::ReadSnapshot(error)) => unavailable(error),
                    error => internal(error),
                });
            }
        };
        // Lets the caller read its own write. The command is committed either way.
        if let Err(error) = self.tasks.refresh(key).await {
            tracing::warn!(%error, task = %key, "could not project an accepted task command");
        }
        let mut events = Vec::new();
        for (index, event) in result.events.iter().enumerate() {
            let event_type = event.event_type().map_err(internal)?;
            let content = EventEncode::encode(event).map_err(internal)?;
            events.push(decided(command_id.event_id(index), event_type, content));
        }
        Ok(DecideResponse {
            stream_position: result.stream_position.as_u64(),
            events,
        })
    }
}

fn decided(id: EventId, event_type: &str, content: Vec<u8>) -> DecidedEvent {
    DecidedEvent {
        id: id.to_string(),
        event: MessageField::some(Any {
            type_url: format!("{TYPE_URL_PREFIX}{event_type}"),
            value: content.into(),
            ..Any::default()
        }),
    }
}
