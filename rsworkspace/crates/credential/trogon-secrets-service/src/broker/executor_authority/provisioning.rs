use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use async_nats::jetstream;
use clap::Subcommand;
use serde::Deserialize;
use trogon_credential_domain::RuntimeServiceId;
use trogon_decider_runtime::StreamPosition;
use trogon_nats::{NatsAuth, NatsConfig, NatsSettings};
use trogon_std::env::SystemEnv;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PrincipalId;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::jetstream::{ExecutorRegistrationStoreError, JetStreamExecutorRegistrationOwner};
use super::{AuthoritativeExecutorRegistration, ExecutorProjectScope};
use crate::broker::store::{RestoreFence, RestoreFenceError};
use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::{RequesterXkey, TenantAccount};

/// Operator writes to an existing protected executor registration history.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum ExecutorRegistrationCommand {
    /// Issues or renews the exact approved executor registration.
    Issue {
        #[arg(long)]
        registration_file: PathBuf,
    },
    /// Withdraws the exact currently issued executor registration.
    Withdraw {
        #[arg(long)]
        registration_file: PathBuf,
    },
}

impl ExecutorRegistrationCommand {
    /// Authenticates with the operator's history and restore identities and executes one command.
    pub async fn run(self) -> Result<StreamPosition, ExecutorProvisioningError> {
        let path = match &self {
            Self::Issue { registration_file } | Self::Withdraw { registration_file } => registration_file,
        };
        let input = std::fs::read_to_string(path).map_err(ExecutorProvisioningError::Read)?;
        let wire: ProvisioningWire = toml::from_str(&input).map_err(|_| ExecutorProvisioningError::Parse)?;
        let registration = wire.registration.try_into()?;
        let history = wire.history_nats.resolve()?;
        let restore = wire.restore_nats.resolve()?;
        let restore = trogon_nats::connect(&restore, NATS_CONNECT_TIMEOUT)
            .await
            .map(jetstream::new)
            .map_err(|_| ExecutorProvisioningError::RestoreConnect)?;
        let fence = RestoreFence::open(&restore).await?;
        let history = trogon_nats::connect(&history, NATS_CONNECT_TIMEOUT)
            .await
            .map(jetstream::new)
            .map_err(|_| ExecutorProvisioningError::HistoryConnect)?;
        let owner =
            JetStreamExecutorRegistrationOwner::open(&history, &wire.events_stream, &wire.snapshots_bucket, fence)
                .await?;
        let position = match self {
            Self::Issue { .. } => owner.issue(wire.expected_revision, registration).await?,
            Self::Withdraw { .. } => owner.withdraw(wire.expected_revision, registration).await?,
        };
        Ok(position)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProvisioningWire {
    history_nats: NatsWire,
    restore_nats: NatsWire,
    events_stream: String,
    snapshots_bucket: String,
    expected_revision: u64,
    registration: RegistrationWire,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NatsWire {
    url: String,
    creds: Option<String>,
    ca: Option<String>,
}

impl NatsWire {
    fn resolve(self) -> Result<NatsConfig, ExecutorProvisioningError> {
        if self.url.split(',').any(|server| server.trim().is_empty()) {
            return Err(ExecutorProvisioningError::MissingNatsServer);
        }
        let has_credentials = self.creds.is_some();
        let config = NatsSettings {
            url: Some(self.url),
            creds: self.creds,
            ca: self.ca,
            ..Default::default()
        }
        .resolve(&SystemEnv);
        if has_credentials && !matches!(config.auth, NatsAuth::Credentials(_)) {
            return Err(ExecutorProvisioningError::InvalidCredentials);
        }
        Ok(config)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrationWire {
    tenant_id: String,
    tenant_account: String,
    principal: String,
    revision: u64,
    recovery_fence: u64,
    reply_xkey: String,
    issued_at_unix_seconds: u64,
    expires_at_unix_seconds: u64,
    project_scope: ProjectScopeWire,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ProjectScopeWire {
    AllProjects,
    Only { projects: Vec<String> },
}

impl TryFrom<RegistrationWire> for AuthoritativeExecutorRegistration {
    type Error = ExecutorProvisioningError;

    fn try_from(wire: RegistrationWire) -> Result<Self, Self::Error> {
        let account =
            TenantAccount::parse(&wire.tenant_account).map_err(|_| ExecutorProvisioningError::TenantAccount)?;
        let service = RuntimeServiceId::new(&wire.principal).map_err(|_| ExecutorProvisioningError::Principal)?;
        let reply_xkey = RequesterXkey::parse(&wire.reply_xkey).map_err(|_| ExecutorProvisioningError::ReplyKey)?;
        let issued_at = unix_time(wire.issued_at_unix_seconds)?;
        let expires_at = unix_time(wire.expires_at_unix_seconds)?;
        let project_scope = match wire.project_scope {
            ProjectScopeWire::AllProjects => ExecutorProjectScope::AllProjects,
            ProjectScopeWire::Only { projects } => {
                ExecutorProjectScope::Only(projects.into_iter().map(|value| ProjectId { value }).collect())
            }
        };
        Ok(Self {
            tenant_id: NodeId { value: wire.tenant_id },
            tenant_account: account,
            principal_id: PrincipalId {
                value: service.as_str().to_owned(),
            },
            registration_revision: wire.revision,
            recovery_fence: wire.recovery_fence,
            reply_xkey,
            project_scope,
            issued_at,
            expires_at,
        })
    }
}

fn unix_time(seconds: u64) -> Result<SystemTime, ExecutorProvisioningError> {
    SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))
        .ok_or(ExecutorProvisioningError::Time)
}

#[derive(Debug, thiserror::Error)]
pub enum ExecutorProvisioningError {
    #[error("could not read the executor registration file")]
    Read(#[source] std::io::Error),
    #[error("invalid executor registration file")]
    Parse,
    #[error("executor registration requires an explicit NATS endpoint for each authority")]
    MissingNatsServer,
    #[error("executor registration requires a valid NATS credentials-file reference")]
    InvalidCredentials,
    #[error("executor tenant account is invalid")]
    TenantAccount,
    #[error("executor principal is invalid")]
    Principal,
    #[error("executor public reply key is invalid")]
    ReplyKey,
    #[error("executor registration timestamp is out of range")]
    Time,
    #[error("could not connect to the executor registration history")]
    HistoryConnect,
    #[error("could not connect to the executor restore authority")]
    RestoreConnect,
    #[error("could not open the executor restore fence")]
    Restore(#[from] RestoreFenceError),
    #[error("executor registration command did not confirm a current-epoch write")]
    Store(#[from] ExecutorRegistrationStoreError),
}
