//! Sends Files commands and the `GetFileImport` query as one principal.
//!
//! A refusal is a result, not an error: the worker and the sweeper ack the
//! message that caused it. A host fault comes back as [`CommandOutcome::Fault`]
//! and a transport failure as [`ClientError`]; both leave the message for a
//! redelivery.

use bytes::Bytes;
use trogon_decider_nats_server::PrincipalPrefix;
use trogon_decider_nats_server::constants::{DECIDE_METHOD_NAME, DECIDER_SERVICE_NAME, NATS_SERVICE_ERROR_CODE_HEADER};
use trogon_decider_nats_server::status::find_detail;
use trogon_decider_runtime::{CommandId, StreamPosition};
use trogon_files_domain::constants::FILES_ERROR_DOMAIN;
use trogon_files_domain::domain::{FileImportId, RequesterRef};
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_base_proto::trogonai::decider::v1;
use trogonai_files_proto::imports::v1alpha1;

use buffa::{Message, MessageField, MessageName};
use buffa_types::google::protobuf::Any;

use crate::constants::{FILE_IMPORT_SERVICE_NAME, GET_FILE_IMPORT_METHOD_NAME};
use crate::wire::WireCommand;

/// How the host answered a command.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandOutcome {
    /// The decision is on the stream, or the command changed nothing.
    Accepted { stream_position: Option<StreamPosition> },
    /// The Files module refused the command; `code` is its `ErrorInfo.reason`.
    Refused { code: String, message: String },
    /// The host could not decide; a redelivery may succeed.
    Fault(Status),
}

/// How the host answered `GetFileImport`.
#[derive(Debug, Clone, PartialEq)]
pub enum ImportLookup {
    Found(v1alpha1::GetFileImportResponse),
    NotFound,
    Fault(Status),
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("request to '{subject}' failed: {source}")]
    Request {
        subject: String,
        #[source]
        source: async_nats::RequestError,
    },
    #[error("reply on '{subject}' is not a {message}: {reason}")]
    Undecodable {
        subject: String,
        message: &'static str,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct FilesClient {
    nats: async_nats::Client,
    decide_subject: String,
    query_subject: String,
}

impl FilesClient {
    pub fn new(nats: async_nats::Client, prefix: &PrincipalPrefix) -> Self {
        Self {
            nats,
            decide_subject: format!("{prefix}.{DECIDER_SERVICE_NAME}.{DECIDE_METHOD_NAME}"),
            query_subject: format!("{prefix}.{FILE_IMPORT_SERVICE_NAME}.{GET_FILE_IMPORT_METHOD_NAME}"),
        }
    }

    pub async fn send<M: Message + MessageName>(
        &self,
        command: &WireCommand<M>,
    ) -> Result<CommandOutcome, ClientError> {
        self.decide(&command.message, command.command_id, None).await
    }

    /// Sends `command` under `command_id`, appending only if the stream is
    /// still at `expected_revision` when one is given.
    pub async fn decide<M: Message + MessageName>(
        &self,
        command: &M,
        command_id: CommandId,
        expected_revision: Option<StreamPosition>,
    ) -> Result<CommandOutcome, ClientError> {
        let request = v1::DecideRequest {
            command: MessageField::some(Any::pack(command, M::TYPE_URL)),
            command_id: Some(command_id.to_string()),
            expected_revision: expected_revision.map(|position| position.as_u64()),
        };
        let reply = self.request(&self.decide_subject, request.encode_to_vec()).await?;
        match reply {
            Reply::Body(body) => {
                let response = decode::<v1::DecideResponse>(&self.decide_subject, "DecideResponse", &body)?;
                Ok(CommandOutcome::Accepted {
                    stream_position: StreamPosition::try_new(response.stream_position).ok(),
                })
            }
            Reply::Status(status) => Ok(command_status(status)),
        }
    }

    pub async fn get_file_import(
        &self,
        file_import_id: &FileImportId,
        requester: &RequesterRef,
    ) -> Result<ImportLookup, ClientError> {
        let request = v1alpha1::GetFileImportRequest {
            file_import_id: MessageField::some(file_import_id.to_proto()),
            requester_ref: MessageField::some(requester.to_proto()),
        };
        match self.request(&self.query_subject, request.encode_to_vec()).await? {
            Reply::Body(body) => Ok(ImportLookup::Found(decode(
                &self.query_subject,
                "GetFileImportResponse",
                &body,
            )?)),
            Reply::Status(status) if status.code == Code::NOT_FOUND as i32 => Ok(ImportLookup::NotFound),
            Reply::Status(status) => Ok(ImportLookup::Fault(status)),
        }
    }

    async fn request(&self, subject: &str, payload: Vec<u8>) -> Result<Reply, ClientError> {
        let message = self
            .nats
            .request(subject.to_owned(), Bytes::from(payload))
            .await
            .map_err(|source| ClientError::Request {
                subject: subject.to_owned(),
                source,
            })?;
        let is_error = message
            .headers
            .as_ref()
            .is_some_and(|headers| headers.get(NATS_SERVICE_ERROR_CODE_HEADER).is_some());
        if is_error {
            Ok(Reply::Status(decode(subject, "google.rpc.Status", &message.payload)?))
        } else {
            Ok(Reply::Body(message.payload))
        }
    }
}

enum Reply {
    Body(Bytes),
    Status(Status),
}

fn command_status(status: Status) -> CommandOutcome {
    let refusal = (status.code == Code::FAILED_PRECONDITION as i32)
        .then(|| find_detail::<ErrorInfo>(&status))
        .flatten()
        .filter(|info| info.domain == FILES_ERROR_DOMAIN);
    match refusal {
        Some(info) => CommandOutcome::Refused {
            code: info.reason,
            message: status.message,
        },
        None => CommandOutcome::Fault(status),
    }
}

fn decode<M: Message + Default>(subject: &str, message: &'static str, bytes: &[u8]) -> Result<M, ClientError> {
    M::decode_from_slice(bytes).map_err(|error| ClientError::Undecodable {
        subject: subject.to_owned(),
        message,
        reason: error.to_string(),
    })
}
