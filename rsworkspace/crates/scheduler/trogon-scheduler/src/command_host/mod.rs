//! Scheduler commands over core NATS request/reply (ADR 0057 and ADR 0082).
//!
//! Enable the `command-host` feature. Use one tenant account and grant each
//! principal publish access only on its own
//! `{prefix}.{kind}.{id}.DeciderService.Decide` subject. Restrict the host
//! account to the scheduler store and client reply inboxes. Derive schedule
//! IDs from [`crate::ScheduleOwner`] using the same mapped principal tokens.
//! Use a fresh number for each new revision of a schedule.
//!
//! Send an `application/protobuf` `trogonai.decider.v1.DecideRequest` with
//! `CreateSchedule`, `PauseSchedule`, `ResumeSchedule` or `RemoveSchedule`
//! packed in `command`. Success returns `DecideResponse` with the appended
//! events. When `Nats-Service-Error-Code` is present, decode the body as
//! `google.rpc.Status` and inspect `ErrorInfo.domain` and `ErrorInfo.reason`.
//!
//! For retry protection supply a command UUID. Reuse it with the same
//! command bytes, type URL and expected revision on the same schedule.
//! A retry returns the original acceptance from retained event history,
//! even after later changes. Omitting the UUID makes each request distinct.

mod authorization;
mod history;
mod refusal;

use async_nats::{Client, HeaderMap, Subscriber};
use buffa::{Message, MessageField};
use buffa_types::google::protobuf::Any;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use trogon_decider_nats_server::constants::{
    CONTENT_TYPE_HEADER, NATS_SERVICE_ERROR_CODE_HEADER, NATS_SERVICE_ERROR_HEADER, PROTOBUF_CONTENT_TYPE,
    TYPE_URL_PREFIX,
};
use trogon_decider_nats_server::{
    CommandEndpoint, CommandEndpointError, CommandRequest, FaultClass, TenantPosition, status,
};
use trogon_decider_runtime::{
    AdmissionError, CommandError, CommandPrincipal, DeciderRuntime, DecisionError, EventEncode, EventId, EventType,
    Headers, Native, StoreError, StreamPosition,
};
use trogon_scheduler_domain::{CommandWireError, ScheduleState, ScheduleTerminalReason};
use trogonai_base_proto::google::rpc::Status;
use trogonai_base_proto::trogonai::decider::v1::{DecideResponse, DecidedEvent};
use trogonai_scheduler_proto::{
    CREATE_SCHEDULE_TYPE_URL, PAUSE_SCHEDULE_TYPE_URL, REMOVE_SCHEDULE_TYPE_URL, RESUME_SCHEDULE_TYPE_URL, v1,
};

use crate::constants::COMMAND_FINGERPRINT;
use crate::store::EventStore;
use crate::{CreateSchedule, PauseSchedule, RemoveSchedule, ResumeSchedule, SchedulerError};
use authorization::{OwnerPolicy, ScheduleCommand};
use history::{CommandHistory, HistoryError};
use refusal::Refusal;

pub use authorization::SubjectAccess;
pub use history::{RouteError, RoutedDecider};
pub use trogon_decider_nats_server::SubjectPrefix;

#[derive(Debug, thiserror::Error)]
pub enum CommandHostError {
    #[error(transparent)]
    Endpoint(#[from] CommandEndpointError),
    #[error("failed to subscribe to scheduler commands: {0}")]
    Subscribe(#[from] async_nats::SubscribeError),
    #[error("failed to answer scheduler command: {0}")]
    Publish(#[from] async_nats::PublishError),
}

pub struct ScheduleCommandHost<A> {
    client: Client,
    messages: Subscriber,
    endpoint: CommandEndpoint,
    store: EventStore,
    policy: OwnerPolicy<A>,
    route: Option<RoutedDecider>,
}

impl<A: Fn(&CommandPrincipal, SubjectAccess<'_>) -> bool + Send + Sync> ScheduleCommandHost<A> {
    /// Bind in a single tenant account. The policy must grant only the
    /// caller's own delivery and sampling subjects.
    pub async fn subscribe(
        client: Client,
        prefix: SubjectPrefix,
        store: EventStore,
        policy: A,
    ) -> Result<Self, CommandHostError> {
        let endpoint = CommandEndpoint::new(prefix, TenantPosition::Absent)?;
        let messages = client
            .queue_subscribe(endpoint.subscription().to_owned(), "scheduler".into())
            .await?;
        Ok(Self {
            client,
            messages,
            endpoint,
            store,
            policy: OwnerPolicy(policy),
            route: None,
        })
    }

    /// Require the routed component for every public schedule decision.
    pub fn with_routed_decider(mut self, route: RoutedDecider) -> Self {
        self.route = Some(route);
        self
    }

    pub async fn serve(mut self) -> Result<(), CommandHostError> {
        while let Some(message) = self.messages.next().await {
            let Some(reply) = message.reply else { continue };
            let result = self
                .decide(message.subject.as_str(), &message.payload, message.headers.as_ref())
                .await;
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE_HEADER, PROTOBUF_CONTENT_TYPE);
            let body = match result {
                Ok(response) => response.encode_to_vec(),
                Err(mut status) => {
                    status.message.retain(|c| !c.is_control());
                    headers.insert(NATS_SERVICE_ERROR_CODE_HEADER, status.code.to_string());
                    headers.insert(NATS_SERVICE_ERROR_HEADER, status.message.clone());
                    status.encode_to_vec()
                }
            };
            self.client.publish_with_headers(reply, headers, body.into()).await?;
        }
        Ok(())
    }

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
        let input = CommandRequest::parse(payload, headers)
            .map_err(|error| status::faulted(FaultClass::InvalidRequest, &error))?;
        let value = &input.command().payload;
        let trace = ["traceparent", "tracestate"]
            .into_iter()
            .filter_map(|name| headers?.get(name).map(|value| (name, value.as_str())));
        let metadata =
            Headers::from_entries(trace).map_err(|error| status::faulted(FaultClass::InvalidRequest, &error))?;
        match input.command().type_.as_str() {
            CREATE_SCHEDULE_TYPE_URL => {
                self.run(
                    decode::<v1::CreateSchedule, CreateSchedule>(value)?,
                    principal,
                    &input,
                    metadata,
                )
                .await
            }
            PAUSE_SCHEDULE_TYPE_URL => {
                self.run(
                    decode::<v1::PauseSchedule, PauseSchedule>(value)?,
                    principal,
                    &input,
                    metadata,
                )
                .await
            }
            RESUME_SCHEDULE_TYPE_URL => {
                self.run(
                    decode::<v1::ResumeSchedule, ResumeSchedule>(value)?,
                    principal,
                    &input,
                    metadata,
                )
                .await
            }
            REMOVE_SCHEDULE_TYPE_URL => {
                self.run(
                    decode::<v1::RemoveSchedule, RemoveSchedule>(value)?,
                    principal,
                    &input,
                    metadata,
                )
                .await
            }
            _ => Err(status::faulted(
                FaultClass::Unroutable,
                &std::io::Error::other("unknown schedule command"),
            )),
        }
    }

    async fn run<C>(
        &self,
        command: C,
        principal: CommandPrincipal,
        input: &CommandRequest,
        mut metadata: Headers,
    ) -> Result<DecideResponse, Status>
    where
        C: ScheduleCommand<State = ScheduleState, Event = v1::ScheduleEvent> + Sync,
        C::DecideError: Refusal + 'static,
    {
        let digest = Sha256::new()
            .chain_update(
                input
                    .expected_revision()
                    .map_or(0, StreamPosition::as_u64)
                    .to_be_bytes(),
            )
            .chain_update(input.command().type_.as_bytes())
            .chain_update([0])
            .chain_update(&input.command().payload)
            .finalize();
        let history = CommandHistory::new(
            &self.store,
            command.stream_id(),
            input,
            hex::encode(digest),
            self.route.as_ref(),
        );
        if let Some(route) = &self.route {
            route
                .check()
                .await
                .map_err(|error| status::faulted(FaultClass::Internal, &error))?;
            metadata
                .insert(
                    "scheduler-wasm-sha256"
                        .parse()
                        .map_err(|error| status::faulted(FaultClass::Internal, &error))?,
                    route.digest(),
                )
                .map_err(|error| status::faulted(FaultClass::Internal, &error))?;
        }
        metadata
            .insert(
                COMMAND_FINGERPRINT
                    .parse()
                    .map_err(|error| status::faulted(FaultClass::Internal, &error))?,
                &history.digest,
            )
            .map_err(|error| status::faulted(FaultClass::Internal, &error))?;
        let outcome = DeciderRuntime::new(&history, Native)
            .with_authorizer(&self.policy)
            .execute(&command)
            .with_principal(principal)
            .with_expected_revision(input.expected_revision())
            .with_headers(metadata)
            .with_command_id(history.command_id)
            .await;

        let result = match outcome {
            Ok(result) => result,
            Err(CommandError::Store(
                StoreError::ReadStream(HistoryError::Accepted(record))
                | StoreError::Append(HistoryError::Accepted(record)),
            )) => {
                return Ok(DecideResponse {
                    stream_position: record.stream_position.as_u64(),
                    events: vec![decided(record.event.id, &record.event.r#type, record.event.content)],
                });
            }
            Err(CommandError::Store(
                StoreError::ReadStream(error @ HistoryError::ReusedKey)
                | StoreError::Append(error @ HistoryError::ReusedKey),
            )) => {
                return Err(status::faulted(FaultClass::InvalidRequest, &error));
            }
            Err(CommandError::Decision(
                error @ DecisionError::Terminal {
                    reason: ScheduleTerminalReason::Removed,
                    ..
                },
            )) => {
                history
                    .check_rejection("already-terminal", &error.to_string())
                    .await
                    .map_err(|fault| status::faulted(FaultClass::Internal, &fault))?;
                return Err(status::rejected(
                    "scheduler.schedules",
                    "SCHEDULE_DELETED",
                    format!("schedule '{}' was deleted", command.stream_id()),
                    &[],
                ));
            }
            Err(CommandError::Decision(DecisionError::Rejected(error))) => {
                history
                    .check_rejection("rejected", &error.to_string())
                    .await
                    .map_err(|fault| status::faulted(FaultClass::Internal, &fault))?;
                return Err(error.status());
            }
            Err(CommandError::Admission(AdmissionError::Unauthorized(error))) => return Err(status::denied(&error)),
            Err(CommandError::Admission(AdmissionError::Overloaded(error))) => return Err(status::shed(error)),
            Err(CommandError::Admission(AdmissionError::PreconditionConflict(error))) => {
                return Err(status::faulted(FaultClass::UnsatisfiablePrecondition, &error));
            }
            Err(CommandError::Store(StoreError::Append(HistoryError::AlreadyExists))) => {
                return Err(crate::CreateScheduleDecideError::AlreadyExists {
                    id: command.stream_id().clone(),
                }
                .status());
            }
            Err(CommandError::Store(StoreError::Append(HistoryError::Store(
                error @ SchedulerError::OptimisticConcurrencyConflict { .. },
            )))) => {
                return Err(status::faulted(FaultClass::Conflict, &error));
            }
            Err(CommandError::Store(
                StoreError::ReadStream(HistoryError::Store(error)) | StoreError::Append(HistoryError::Store(error)),
            )) => {
                return Err(status::faulted(FaultClass::Storage, &error));
            }
            Err(error) => return Err(status::faulted(FaultClass::Internal, &error)),
        };
        let mut events = Vec::new();
        for (index, event) in result.events.iter().enumerate() {
            let event_type = event
                .event_type()
                .map_err(|error| status::faulted(FaultClass::Internal, &error))?;
            let content = EventEncode::encode(event).map_err(|error| status::faulted(FaultClass::Internal, &error))?;
            events.push(decided(history.command_id.event_id(index), event_type, content));
        }
        Ok(DecideResponse {
            stream_position: result.stream_position.as_u64(),
            events,
        })
    }
}

fn decode<M: Message, C: TryFrom<M, Error = CommandWireError>>(value: &[u8]) -> Result<C, Status> {
    let wire = M::decode_from_slice(value).map_err(|error| status::faulted(FaultClass::InvalidRequest, &error))?;
    C::try_from(wire).map_err(|error| status::faulted(FaultClass::InvalidRequest, &error))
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
