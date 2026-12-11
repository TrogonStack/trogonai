use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use buffa::{Message, MessageField, MessageName};
use buffa_types::google::protobuf::Any;
use trogon_files_domain::domain::{ConnectionResourceName, ProviderFileRef};
use trogon_std::env::ReadEnv;
use trogonai_proto::decider::v1::DecideRequest;
use trogonai_proto::files::imports::v1alpha1::{
    GetFileImportRequest, GetFileImportResponse, ImportFile, RetryFileImport,
};
use uuid::Uuid;

use super::constants::{
    CONNECTION_ID_ENV, CONNECTION_PROJECT_ENV, DECIDE_METHOD, DECIDER_SERVICE, FILE_IMPORT_SERVICE,
    FILES_PRINCIPAL_ENV, FILES_PRINCIPAL_KIND, FILES_SUBJECT_ENV, FILES_SUBJECT_PREFIX, GET_FILE_IMPORT_METHOD,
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
        if let Some(error) = reply_error(&reply) {
            bail!("Files refused the command on '{}': {error}", self.decide_subject);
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
        if let Some(code) = error_code(&reply) {
            if code == 5 {
                return Ok(None);
            }
            bail!(
                "GetFileImport on '{}' failed: {}",
                self.query_subject,
                reply_error(&reply).unwrap_or_else(|| format!("code {code}"))
            );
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

fn reply_error(message: &async_nats::Message) -> Option<String> {
    let code = error_code(message)?;
    let detail = message
        .headers
        .as_ref()
        .and_then(|headers| headers.get("Nats-Service-Error"))
        .map(|value| value.as_str().to_owned())
        .unwrap_or_default();
    Some(if detail.is_empty() {
        format!("code {code}")
    } else {
        format!("code {code}: {detail}")
    })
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
