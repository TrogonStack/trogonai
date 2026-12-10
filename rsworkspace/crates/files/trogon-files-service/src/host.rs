//! Runs Files commands and answers the `GetFileImport` query.
//!
//! Commands arrive as `DecideRequest`s on
//! `files.{kind}.{id}.DeciderService.Decide`, the query as a
//! `GetFileImportRequest` on `files.{kind}.{id}.FileImportService.GetFileImport`.
//! The principal comes from the subject (ADR#0082) and every request goes
//! through [`FileImportAuthorizer`].

use std::error::Error as StdError;
use std::sync::Arc;

use buffa::MessageField;
use buffa_types::google::protobuf::Any;
use trogon_decider::{Decider, EventEncode, EventType};
use trogon_decider_nats::{JetStreamStore, OptimisticConcurrencyConflictError, StreamSubjectResolver};
use trogon_decider_nats_server::constants::TYPE_URL_PREFIX;
use trogon_decider_nats_server::status::FaultClass;
use trogon_decider_nats_server::{CommandEndpoint, CommandSubjectError};
use trogon_decider_runtime::{
    CommandAuthorizer, CommandError, CommandExecution, CommandId, CommandPrincipal, Snapshots, StreamPosition,
    TokioSnapshotTaskScheduler, UnauthorizedError,
};
use trogon_files_domain::constants::FILES_ERROR_DOMAIN;
use trogon_files_domain::domain::{FileImportId, TenantAccount};
use trogon_files_domain::{
    AbandonFileImportAttempt, CommandWireError, FileImportAuthorizer, FileImportState, FilesCommand, GetFileImport,
    GetFileImportError, ImportFile, RecordFileFetchFailure, RecordFileStored, RetryFileImport, StartFileImportAttempt,
};
use trogon_identity_types::{SubjectPrincipal, SubjectPrincipalError};
use trogonai_proto::decider::v1;
use trogonai_proto::files::imports::v1alpha1;
use trogonai_proto::google::rpc::{Code, ErrorInfo, Status};
use uuid::Uuid;

use crate::constants::{CONFLICT_RETRIES, FILE_IMPORT_SERVICE_NAME, FILES_SUBJECT_PREFIX, GET_FILE_IMPORT_METHOD_NAME};
use crate::reader::FileImportReader;
use crate::refusal::Refusal;
use crate::reply::FilesReply;
use crate::subjects::FileImportSubjects;

#[derive(Clone)]
pub struct FilesHost {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: CommandEndpoint,
    store: JetStreamStore<FileImportSubjects>,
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

#[derive(Debug, thiserror::Error)]
enum QuerySubjectError {
    #[error("subject {0:?} is not this service's GetFileImport subject")]
    Outside(String),
    #[error("subject does not name a principal: {0}")]
    Principal(#[from] SubjectPrincipalError),
}

struct DecideInput {
    command: Any,
    command_id: CommandId,
    expected_revision: Option<StreamPosition>,
}

impl FilesHost {
    pub fn new(
        endpoint: CommandEndpoint,
        store: JetStreamStore<FileImportSubjects>,
        reader: FileImportReader,
        authorizer: FileImportAuthorizer,
        tenant: TenantAccount,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                endpoint,
                store,
                reader,
                authorizer,
                tenant,
            }),
        }
    }

    pub fn command_subscription(&self) -> &str {
        self.inner.endpoint.subscription()
    }

    pub fn query_subscription() -> String {
        format!("{FILES_SUBJECT_PREFIX}.*.*.{FILE_IMPORT_SERVICE_NAME}.{GET_FILE_IMPORT_METHOD_NAME}")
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
                let command = RecordFileStored::try_from(&decode::<v1alpha1::RecordFileStored>(value)?)?;
                self.run(command, principal, &input).await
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
        let mut execution = CommandExecution::new(&inner.store, &command)
            .with_snapshot(Snapshots::new(&inner.store, <C as Decider>::SNAPSHOT_CADENCE))
            .with_task_runtime(TokioSnapshotTaskScheduler)
            .with_command_id(input.command_id)
            .with_expected_revision(input.expected_revision)
            .with_principal(principal)
            .with_authorizer(&inner.authorizer);
        if input.expected_revision.is_none() {
            execution = execution.with_conflict_retry(CONFLICT_RETRIES);
        }
        match execution.execute().await {
            Ok(result) => decided(input.command_id, result.stream_position, result.events.iter()),
            Err(CommandError::Decide(refusal)) if refusal.is_no_change() => {
                match inner
                    .store
                    .subject_resolver()
                    .resolve_subject_state(inner.reader.events_stream(), command.stream_id())
                    .await
                {
                    Ok(state) => decided(
                        input.command_id,
                        state.current_position.map_or(0, StreamPosition::as_u64),
                        std::iter::empty(),
                    ),
                    Err(error) => FilesReply::faulted(FaultClass::Storage, &error),
                }
            }
            Err(CommandError::Decide(refusal)) if refusal.is_corrupt_state() => {
                FilesReply::faulted(FaultClass::Storage, &refusal)
            }
            Err(CommandError::Decide(refusal)) => FilesReply::refused(&refusal),
            Err(CommandError::Unauthorized(error)) => FilesReply::denied(&error),
            Err(CommandError::Overloaded(error)) => FilesReply::shed(error),
            Err(error @ CommandError::PreconditionConflict(_)) => {
                FilesReply::faulted(FaultClass::UnsatisfiablePrecondition, &error)
            }
            Err(CommandError::Append(ref append)) if carries_write_conflict(append) => {
                FilesReply::faulted(FaultClass::Conflict, append)
            }
            Err(error @ (CommandError::ReadSnapshot(_) | CommandError::ReadStream(_) | CommandError::Append(_))) => {
                FilesReply::faulted(FaultClass::Storage, &error)
            }
            Err(error) => FilesReply::faulted(FaultClass::Internal, &error),
        }
    }

    pub async fn get_file_import(&self, subject: &str, payload: &[u8]) -> FilesReply {
        let principal = match query_principal(subject) {
            Ok(principal) => principal,
            Err(error @ QuerySubjectError::Outside(_)) => return FilesReply::faulted(FaultClass::Unroutable, &error),
            Err(error) => return FilesReply::unauthenticated(&error),
        };
        let query = match decode::<v1alpha1::GetFileImportRequest>(payload)
            .and_then(|wire| GetFileImport::try_from(&wire).map_err(RequestError::from))
        {
            Ok(query) => query,
            Err(error) => return FilesReply::faulted(FaultClass::InvalidRequest, &error),
        };
        if let Err(denied) = self.inner.authorizer.authorize(&principal, &query) {
            return FilesReply::denied(&UnauthorizedError::Denied(denied));
        }
        let loaded = match self.inner.reader.load(&query.file_import_id).await {
            Ok(loaded) => loaded,
            Err(error) => return FilesReply::faulted(FaultClass::Storage, &error),
        };
        match query.answer(&loaded.state) {
            Ok(response) => FilesReply::response(&response),
            Err(error @ GetFileImportError::NotFound { .. }) => FilesReply::ServiceError(not_found(&error)),
            Err(error @ GetFileImportError::CorruptState(_)) => FilesReply::faulted(FaultClass::Storage, &error),
        }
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

fn query_principal(subject: &str) -> Result<CommandPrincipal, QuerySubjectError> {
    let outside = || QuerySubjectError::Outside(subject.to_owned());
    let mut tokens = subject.split('.');
    let (
        Some(FILES_SUBJECT_PREFIX),
        Some(kind),
        Some(id),
        Some(FILE_IMPORT_SERVICE_NAME),
        Some(GET_FILE_IMPORT_METHOD_NAME),
        None,
    ) = (
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
    )
    else {
        return Err(outside());
    };
    let principal = SubjectPrincipal::from_tokens(kind, id)?;
    Ok(CommandPrincipal::new(principal.kind(), principal.principal_id()))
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
