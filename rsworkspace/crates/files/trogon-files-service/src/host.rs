//! Runs Files commands and answers the `GetFileImport` query.
//!
//! Commands arrive as `DecideRequest`s on
//! `files.{kind}.{id}.DeciderService.Decide`, the query as a
//! `GetFileImportRequest` on `files.{kind}.{id}.FileImportService.GetFileImport`.
//! The principal comes from the subject (ADR#0082) and every request goes
//! through [`FileImportAuthorizer`]. The query is a
//! [`QueryHandler`] on the decider host's generic query endpoint.

use std::error::Error as StdError;
use std::sync::Arc;

use buffa::MessageField;
use buffa_types::google::protobuf::Any;
use futures::future::BoxFuture;
use trogon_decider::{Decider, EventEncode, EventType};
use trogon_decider_nats::{JetStreamStore, OptimisticConcurrencyConflictError};
use trogon_decider_nats_server::constants::TYPE_URL_PREFIX;
use trogon_decider_nats_server::status::FaultClass;
use trogon_decider_nats_server::{
    CommandEndpoint, CommandSubjectError, QueryDispatcher, QueryEndpoint, QueryEndpointError, QueryHandler, QueryReply,
    QueryRequest,
};
use trogon_decider_runtime::{
    AdmissionError, CommandAuthorizer, CommandError, CommandExecution, CommandId, CommandPrincipal, DecisionError,
    ReplayError, SnapshotCadence, Snapshots, StoreError, StreamPosition, TokioSnapshotTaskScheduler, UnauthorizedError,
};
use trogon_files_domain::constants::FILES_ERROR_DOMAIN;
use trogon_files_domain::domain::{FileImportId, TenantAccount};
use trogon_files_domain::{
    AbandonFileImportAttempt, CommandWireError, FileImportAuthorizer, FileImportState, FilesCommand, GetFileImport,
    GetFileImportError, ImportFile, RecordFileFetchFailure, RecordFileStored, RetryFileImport, StartFileImportAttempt,
};
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_base_proto::trogonai::decider::v1;
use trogonai_files_proto::imports::v1alpha1;
use uuid::Uuid;

use crate::constants::{CONFLICT_RETRIES, FILE_IMPORT_SERVICE_NAME, GET_FILE_IMPORT_METHOD_NAME};
use crate::reader::FileImportReader;
use crate::refusal::Refusal;
use crate::reply::FilesReply;
use crate::strict_store::StrictImportStore;
use crate::subjects::FileImportSubjects;

#[derive(Clone)]
pub struct FilesHost {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: CommandEndpoint,
    query_endpoint: QueryEndpoint,
    store: JetStreamStore<FileImportSubjects>,
    commands: StrictImportStore,
    snapshot_cadence: SnapshotCadence,
    reader: FileImportReader,
    authorizer: FileImportAuthorizer,
    tenant: TenantAccount,
}

#[derive(Debug, thiserror::Error)]
enum RequestError {
    #[error("payload is not a {message}: {reason}")]
    Undecodable { message: &'static str, reason: String },
    #[error("DecideRequest carries no command")]
    NoCommand,
    #[error("files commands must carry a command_id, so a redelivery appends the same event ids")]
    MissingCommandId,
    #[error("command_id '{0}' is not a UUID")]
    CommandId(String),
    #[error("expected_revision 0 is not a revision")]
    ExpectedRevisionZero,
    #[error("command type '{0}' is not a files command")]
    UnknownCommand(String),
    #[error(transparent)]
    Wire(#[from] CommandWireError),
}

struct DecideInput {
    command: Any,
    command_id: CommandId,
    expected_revision: Option<StreamPosition>,
}

impl FilesHost {
    pub fn new(
        endpoint: CommandEndpoint,
        query_endpoint: QueryEndpoint,
        store: JetStreamStore<FileImportSubjects>,
        reader: FileImportReader,
        authorizer: FileImportAuthorizer,
        tenant: TenantAccount,
        snapshot_cadence: SnapshotCadence,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                endpoint,
                query_endpoint,
                commands: StrictImportStore::new(store.clone()),
                store,
                reader,
                authorizer,
                tenant,
                snapshot_cadence,
            }),
        }
    }

    pub fn command_subscription(&self) -> &str {
        self.inner.endpoint.subscription()
    }

    /// Builds the query endpoint for the same prefix and tenant position as
    /// this host's command endpoint.
    pub fn query_endpoint_for(endpoint: &CommandEndpoint) -> Result<QueryEndpoint, QueryEndpointError> {
        QueryEndpoint::new(
            endpoint.prefix().clone(),
            endpoint.tenant(),
            FILE_IMPORT_SERVICE_NAME,
            GET_FILE_IMPORT_METHOD_NAME,
        )
    }

    /// The dispatcher serving `GetFileImport` through the generic query path.
    pub fn query_dispatcher(&self) -> QueryDispatcher {
        QueryDispatcher::new(Arc::new(self.clone()))
    }

    pub async fn decide(&self, subject: &str, payload: &[u8]) -> FilesReply {
        let principal = match self.inner.endpoint.derive_principal(subject) {
            Ok(principal) => principal,
            Err(error @ CommandSubjectError::OutsideEndpoint { .. }) => {
                return FilesReply::faulted(FaultClass::Unroutable, &error);
            }
            Err(error) => return FilesReply::unauthenticated(&error),
        };
        match self.dispatch(principal, payload).await {
            Ok(reply) => reply,
            Err(RequestError::UnknownCommand(type_url)) => {
                FilesReply::faulted(FaultClass::Unroutable, &RequestError::UnknownCommand(type_url))
            }
            Err(error) => FilesReply::faulted(FaultClass::InvalidRequest, &error),
        }
    }

    async fn dispatch(&self, principal: CommandPrincipal, payload: &[u8]) -> Result<FilesReply, RequestError> {
        let input = decode_decide_request(payload)?;
        let value = &input.command.value[..];
        let reply = match input.command.type_url.as_str() {
            v1alpha1::ImportFile::TYPE_URL => {
                let wire = decode::<v1alpha1::ImportFile>(value)?;
                let command = ImportFile::from_wire(&wire, &self.inner.tenant)?;
                self.run(command, principal, &input).await
            }
            v1alpha1::RetryFileImport::TYPE_URL => {
                let command = RetryFileImport::try_from(&decode::<v1alpha1::RetryFileImport>(value)?)?;
                self.run(command, principal, &input).await
            }
            v1alpha1::StartFileImportAttempt::TYPE_URL => {
                let command = StartFileImportAttempt::try_from(&decode::<v1alpha1::StartFileImportAttempt>(value)?)?;
                self.run(command, principal, &input).await
            }
            v1alpha1::RecordFileStored::TYPE_URL => {
                let wire = decode::<v1alpha1::RecordFileStored>(value)?;
                match RecordFileStored::try_from(&wire) {
                    Ok(command) => self.run(command, principal, &input).await,
                    Err(CommandWireError::ForeignStorageRef(error)) => {
                        match self.inner.authorizer.authorize_command::<RecordFileStored>(&principal) {
                            Ok(()) => FilesReply::refused(&error),
                            Err(denied) => FilesReply::denied(&UnauthorizedError::Denied(denied)),
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            v1alpha1::RecordFileFetchFailure::TYPE_URL => {
                let command = RecordFileFetchFailure::try_from(&decode::<v1alpha1::RecordFileFetchFailure>(value)?)?;
                self.run(command, principal, &input).await
            }
            v1alpha1::AbandonFileImportAttempt::TYPE_URL => {
                let command =
                    AbandonFileImportAttempt::try_from(&decode::<v1alpha1::AbandonFileImportAttempt>(value)?)?;
                self.run(command, principal, &input).await
            }
            other => return Err(RequestError::UnknownCommand(other.to_owned())),
        };
        Ok(reply)
    }

    async fn run<C>(&self, command: C, principal: CommandPrincipal, input: &DecideInput) -> FilesReply
    where
        C: Decider<StreamId = FileImportId, State = FileImportState, Event = v1alpha1::FileImportEvent>
            + FilesCommand
            + Sync,
        C::DecideError: Refusal + 'static,
    {
        let inner = &*self.inner;
        let mut execution = CommandExecution::new(&inner.commands, &command)
            .with_snapshot(Snapshots::new(&inner.store, inner.snapshot_cadence))
            .with_task_runtime(TokioSnapshotTaskScheduler)
            .with_command_id(input.command_id)
            .with_expected_revision(input.expected_revision)
            .with_principal(principal)
            .with_authorizer(&inner.authorizer);
        if input.expected_revision.is_none() {
            execution = execution.with_conflict_retry(CONFLICT_RETRIES);
        }
        let execution = execution.execute_observed().await;
        match execution.result {
            Ok(result) => decided(input.command_id, result.stream_position, result.events.iter()),
            Err(CommandError::Decision(DecisionError::Rejected(refusal))) if refusal.is_no_change() => decided(
                input.command_id,
                execution.observed.map_or(0, StreamPosition::as_u64),
                std::iter::empty(),
            ),
            Err(CommandError::Decision(DecisionError::Rejected(refusal))) => FilesReply::refused(&refusal),
            Err(CommandError::Admission(AdmissionError::Unauthorized(error))) => FilesReply::denied(&error),
            Err(CommandError::Admission(AdmissionError::Overloaded(error))) => FilesReply::shed(error),
            Err(error @ CommandError::Admission(AdmissionError::PreconditionConflict(_))) => {
                FilesReply::faulted(FaultClass::UnsatisfiablePrecondition, &error)
            }
            Err(CommandError::Store(StoreError::Append(ref append))) if carries_write_conflict(append) => {
                FilesReply::faulted(FaultClass::Conflict, append)
            }
            Err(
                error @ (CommandError::Store(_)
                | CommandError::Replay(
                    ReplayError::Decode(_) | ReplayError::InvalidSnapshot(_) | ReplayError::Evolve(_),
                )),
            ) => FilesReply::faulted(FaultClass::Storage, &error),
            Err(error) => FilesReply::faulted(FaultClass::Internal, &error),
        }
    }
}

impl QueryHandler for FilesHost {
    fn endpoint(&self) -> &QueryEndpoint {
        &self.inner.query_endpoint
    }

    fn answer<'a>(&'a self, principal: &'a CommandPrincipal, request: QueryRequest) -> BoxFuture<'a, QueryReply> {
        Box::pin(async move {
            let query = match decode::<v1alpha1::GetFileImportRequest>(request.payload())
                .and_then(|wire| GetFileImport::try_from(&wire).map_err(RequestError::from))
            {
                Ok(query) => query,
                Err(error) => return QueryReply::invalid_request(&error),
            };
            if let Err(denied) = self.inner.authorizer.authorize(principal, &query) {
                return QueryReply::denied(&UnauthorizedError::Denied(denied));
            }
            let loaded = match self.inner.reader.load(&query.file_import_id).await {
                Ok(loaded) => loaded,
                Err(error) => return QueryReply::faulted(FaultClass::Storage, &error),
            };
            match query.answer(&loaded.state) {
                Ok(response) => QueryReply::response(&response),
                Err(error @ GetFileImportError::NotFound { .. }) => QueryReply::from_status(not_found(&error)),
            }
        })
    }
}

fn decode_decide_request(payload: &[u8]) -> Result<DecideInput, RequestError> {
    let request = decode::<v1::DecideRequest>(payload)?;
    let command = request.command.into_option().ok_or(RequestError::NoCommand)?;
    let command_id = request.command_id.ok_or(RequestError::MissingCommandId)?;
    let command_id = Uuid::parse_str(&command_id)
        .map(CommandId::new)
        .map_err(|_| RequestError::CommandId(command_id))?;
    let expected_revision = request
        .expected_revision
        .map(|value| StreamPosition::try_new(value).map_err(|_| RequestError::ExpectedRevisionZero))
        .transpose()?;
    Ok(DecideInput {
        command,
        command_id,
        expected_revision,
    })
}

fn decode<M: buffa::Message + buffa::MessageName>(payload: &[u8]) -> Result<M, RequestError> {
    M::decode_from_slice(payload).map_err(|error| RequestError::Undecodable {
        message: M::FULL_NAME,
        reason: error.to_string(),
    })
}

/// Answers an accepted command. Event ids are the ones the runtime derived from
/// the command id, so they match what the stream holds.
fn decided<'a>(
    command_id: CommandId,
    stream_position: impl Into<u64>,
    events: impl Iterator<Item = &'a v1alpha1::FileImportEvent>,
) -> FilesReply {
    let mut decided = Vec::new();
    for (index, event) in events.enumerate() {
        let (event_type, content) = match (event.event_type(), EventEncode::encode(event)) {
            (Ok(event_type), Ok(content)) => (event_type, content),
            (Err(error), _) => return FilesReply::faulted(FaultClass::Internal, &error),
            (_, Err(error)) => return FilesReply::faulted(FaultClass::Internal, &error),
        };
        decided.push(v1::DecidedEvent {
            id: command_id.event_id(index).to_string(),
            event: MessageField::some(Any {
                type_url: format!("{TYPE_URL_PREFIX}{event_type}"),
                value: content.into(),
                ..Any::default()
            }),
        });
    }
    FilesReply::response(&v1::DecideResponse {
        stream_position: stream_position.into(),
        events: decided,
    })
}

fn not_found(error: &GetFileImportError) -> Status {
    let info = ErrorInfo {
        reason: "FILE_IMPORT_NOT_FOUND".to_owned(),
        domain: FILES_ERROR_DOMAIN.to_owned(),
        ..ErrorInfo::default()
    };
    Status {
        code: Code::NOT_FOUND as i32,
        message: error.to_string(),
        details: vec![Any::pack(&info, <ErrorInfo as buffa::MessageName>::TYPE_URL)],
    }
}

fn carries_write_conflict(error: &(dyn StdError + 'static)) -> bool {
    let mut source = Some(error);
    while let Some(error) = source {
        if error.is::<OptimisticConcurrencyConflictError>() {
            return true;
        }
        source = error.source();
    }
    false
}
