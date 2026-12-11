use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use buffa::{Enumeration as _, Message, MessageField, MessageName};
use buffa_types::google::protobuf::Any;
use trogon_files_domain::constants::FILES_ERROR_DOMAIN;
use trogon_files_domain::domain::{ConnectionResourceName, ProviderFileRef};
use trogon_std::env::ReadEnv;
use trogonai_proto::decider::v1::DecideRequest;
use trogonai_proto::files::imports::v1alpha1::{
    GetFileImportRequest, GetFileImportResponse, ImportFile, RetryFileImport,
};
use trogonai_proto::google::rpc::{Code, ErrorInfo, Status};
use uuid::Uuid;

use super::constants::{
    CONNECTION_ID_ENV, CONNECTION_PROJECT_ENV, DECIDE_METHOD, DECIDER_SERVICE, FILE_IMPORT_SERVICE,
    FILES_PRINCIPAL_ENV, FILES_PRINCIPAL_KIND, FILES_SUBJECT_ENV, FILES_SUBJECT_PREFIX, GET_FILE_IMPORT_METHOD,
    TERMINAL_FILE_REFUSAL_REASONS,
};

/// The Files commands and query the process manager needs. Tests provide a
/// fake; production sends the real NATS requests.
#[async_trait]
pub(crate) trait FileImportClient: Send + Sync {
    async fn import_file(&self, command_id: Uuid, request: ImportFile) -> Result<()>;
    async fn retry_file_import(&self, command_id: Uuid, request: RetryFileImport) -> Result<()>;
    async fn get_file_import(&self, request: GetFileImportRequest) -> Result<Option<GetFileImportResponse>>;
}

/// Resolves the credentialed connection a provider ref is fetched under.
#[async_trait]
pub(crate) trait ConnectionResolver: Send + Sync {
    async fn resolve(&self, provider: &ProviderFileRef) -> Result<ConnectionResourceName>;
}

/// A complete `google.rpc.Status` returned by Files under the NATS error
/// headers. Keeping the decoded status preserves ErrorInfo for callers.
#[derive(Debug)]
pub(crate) struct FilesStatusError {
    pub(crate) subject: String,
    pub(crate) status: Status,
}

impl std::fmt::Display for FilesStatusError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Files returned code {} on '{}': {} ({})",
            status_code(&self.status),
            self.subject,
            self.status.message,
            status_details(&self.status)
        )
    }
}

impl std::error::Error for FilesStatusError {}

impl FilesStatusError {
    fn error_info(&self) -> Option<ErrorInfo> {
        self.status
            .details
            .iter()
            .find_map(|detail| detail.unpack_if::<ErrorInfo>(ErrorInfo::TYPE_URL).ok().flatten())
    }

    /// Whether redelivering the same command or query can make progress.
    pub(crate) fn is_terminal(&self) -> bool {
        let Some(info) = self.error_info() else {
            return false;
        };
        let code = Code::from_i32(self.status.code);
        if matches!(
            code,
            Some(Code::InvalidArgument | Code::NotFound | Code::PermissionDenied | Code::Unauthenticated)
        ) {
            return true;
        }
        let terminal_refusal =
            info.domain == FILES_ERROR_DOMAIN && TERMINAL_FILE_REFUSAL_REASONS.contains(&info.reason.as_str());
        let _ = terminal_refusal;
        if code == Some(Code::FailedPrecondition) {
            return terminal_refusal;
        }
        false
    }
}

pub(crate) fn is_terminal_failure(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        if cause.is::<InvalidFilesRequest>() {
            return true;
        }
        cause
            .downcast_ref::<FilesStatusError>()
            .is_some_and(FilesStatusError::is_terminal)
    })
}

/// A request Board cannot encode validly. Retrying the identical request
/// cannot succeed, so the caller must settle or acknowledge it as terminal.
#[derive(Debug)]
pub(crate) struct InvalidFilesRequest(pub(crate) anyhow::Error);

impl std::fmt::Display for InvalidFilesRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "invalid Files request: {:#}", self.0)
    }
}

impl std::error::Error for InvalidFilesRequest {}

#[derive(Debug, thiserror::Error)]
#[error("Files returned a malformed status body on '{subject}' with code {code}: {source}")]
pub(crate) struct FilesStatusDecodeError {
    subject: String,
    code: i32,
    #[source]
    source: buffa::DecodeError,
}

fn status_code(status: &Status) -> String {
    Code::from_i32(status.code).map_or_else(|| status.code.to_string(), |code| format!("{code:?}"))
}

fn status_details(status: &Status) -> String {
    status
        .details
        .iter()
        .find_map(|detail| detail.unpack_if::<ErrorInfo>(ErrorInfo::TYPE_URL).ok().flatten())
        .map_or_else(
            || "no ErrorInfo".to_owned(),
            |info| format!("{}: {}", info.domain, info.reason),
        )
}

/// Sends Files commands on `files.{kind}.{id}.DeciderService.Decide` and the
/// query on `files.{kind}.{id}.FileImportService.GetFileImport`.
pub(crate) struct NatsFileImportClient {
    nats: async_nats::Client,
    decide_subject: String,
    query_subject: String,
}

impl NatsFileImportClient {
    pub(crate) fn new(nats: async_nats::Client, subject_prefix: &str, principal_id: &str) -> Self {
        let principal = format!("{subject_prefix}.{FILES_PRINCIPAL_KIND}.{principal_id}");
        Self {
            nats,
            decide_subject: format!("{principal}.{DECIDER_SERVICE}.{DECIDE_METHOD}"),
            query_subject: format!("{principal}.{FILE_IMPORT_SERVICE}.{GET_FILE_IMPORT_METHOD}"),
        }
    }

    pub(crate) fn from_env(nats: async_nats::Client, env: &impl ReadEnv) -> Result<Self> {
        let prefix = env
            .var(FILES_SUBJECT_ENV)
            .unwrap_or_else(|_| FILES_SUBJECT_PREFIX.to_owned());
        let principal = env.var(FILES_PRINCIPAL_ENV).unwrap_or_else(|_| "board".to_owned());
        Ok(Self::new(nats, &prefix, &principal))
    }

    async fn decide<M: Message + MessageName>(&self, command_id: Uuid, command: &M) -> Result<()> {
        let request = DecideRequest {
            command: MessageField::some(Any::pack(command, M::TYPE_URL)),
            command_id: Some(command_id.to_string()),
            expected_revision: None,
        };
        let reply = self
            .nats
            .request(self.decide_subject.clone(), request.encode_to_vec().into())
            .await
            .with_context(|| format!("Files command on '{}'", self.decide_subject))?;
        if let Some(error) = reply_status(&self.decide_subject, &reply)? {
            return Err(error.into());
        }
        Ok(())
    }
}

#[async_trait]
impl FileImportClient for NatsFileImportClient {
    async fn import_file(&self, command_id: Uuid, request: ImportFile) -> Result<()> {
        self.decide(command_id, &request).await
    }

    async fn retry_file_import(&self, command_id: Uuid, request: RetryFileImport) -> Result<()> {
        self.decide(command_id, &request).await
    }

    async fn get_file_import(&self, request: GetFileImportRequest) -> Result<Option<GetFileImportResponse>> {
        let reply = self
            .nats
            .request(self.query_subject.clone(), request.encode_to_vec().into())
            .await
            .with_context(|| format!("GetFileImport on '{}'", self.query_subject))?;
        if let Some(error) = reply_status(&self.query_subject, &reply)? {
            if error.status.code == Code::NotFound as i32 {
                return Ok(None);
            }
            return Err(error.into());
        }
        Ok(Some(GetFileImportResponse::decode_from_slice(&reply.payload)?))
    }
}

fn error_code(message: &async_nats::Message) -> Option<i32> {
    message
        .headers
        .as_ref()
        .and_then(|headers| headers.get("Nats-Service-Error-Code"))
        .and_then(|value| value.as_str().parse().ok())
}

fn reply_status(subject: &str, message: &async_nats::Message) -> Result<Option<FilesStatusError>> {
    let Some(code) = error_code(message) else {
        return Ok(None);
    };
    let status = Status::decode_from_slice(&message.payload).map_err(|source| FilesStatusDecodeError {
        subject: subject.to_owned(),
        code,
        source,
    })?;
    Ok(Some(FilesStatusError {
        subject: subject.to_owned(),
        status,
    }))
}

/// One configured connection for every provider account. Deployments that
/// resolve per account replace this resolver.
pub(crate) struct ConfiguredConnectionResolver {
    connection: Option<ConnectionResourceName>,
}

impl ConfiguredConnectionResolver {
    pub(crate) fn from_env(env: &impl ReadEnv) -> Result<Self> {
        let project = env.var(CONNECTION_PROJECT_ENV).ok();
        let id = env.var(CONNECTION_ID_ENV).ok();
        let connection = match (project, id) {
            (Some(project), Some(id)) => Some(ConnectionResourceName::new(project, id)?),
            (None, None) => None,
            _ => bail!("{CONNECTION_PROJECT_ENV} and {CONNECTION_ID_ENV} must be set together"),
        };
        Ok(Self { connection })
    }

    pub(crate) fn is_configured(&self) -> bool {
        self.connection.is_some()
    }
}

#[async_trait]
impl ConnectionResolver for ConfiguredConnectionResolver {
    async fn resolve(&self, _provider: &ProviderFileRef) -> Result<ConnectionResourceName> {
        self.connection
            .clone()
            .context("no Files connection is configured for provider files")
    }
}

pub(crate) type SharedFileImportClient = Arc<dyn FileImportClient>;
pub(crate) type SharedConnectionResolver = Arc<dyn ConnectionResolver>;
