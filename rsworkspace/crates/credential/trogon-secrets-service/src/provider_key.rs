//! Only the custody process receives provider key material.
mod approved;
mod constants;
mod endpoint;
mod history;
mod inventory;
mod plan;
mod provider_endpoint;
#[cfg(test)]
mod tests;

use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::sync::Arc;

use clap::Subcommand;
use trogon_nats::{NatsAuth, NatsTls};
use trogon_secret_store::{OpenBaoAppRole, OpenBaoSecretStore, OpenBaoTransport};
use trogon_std::SecretString;
use trogon_std::env::SystemEnv;
use trogon_std::fs::SystemFs;
use zeroize::Zeroizing;

use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::{ServiceArgs, ServiceConfig, StaticReleasePolicies, StaticTenantOwners};
use constants::MAX_BYTES;
pub use history::History;
use plan::Plan;
pub use provider_endpoint::ProviderEndpoint;

#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum ProviderKeyCommand {
    /// Serve approved enrollment commands using a dedicated custody writer.
    Serve {
        /// Operator-managed enrollment grants and mounted key locations.
        #[arg(long)]
        access: PathBuf,
    },
    /// Generate a non-secret plan for one new provider key.
    Plan {
        #[arg(long)]
        tenant: String,
        #[arg(long)]
        project: String,
        /// Select the provider and, for Bedrock, its deployment region.
        #[arg(long, value_enum, default_value = "openai")]
        endpoint: ProviderEndpoint,
    },
    /// Print the release policy for review before enrollment.
    Policy {
        #[arg(long)]
        plan: PathBuf,
    },
    /// Read a single key from piped stdin. Print the inventory entry on confirmed activation.
    Enroll {
        #[arg(long)]
        plan: PathBuf,
    },
    /// Recover the inventory entry for a confirmed active enrollment without reading the key.
    Show {
        #[arg(long)]
        plan: PathBuf,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderKeyError {
    #[error("invalid provider key plan")]
    Plan,
    #[error("could not generate a provider key reference")]
    Random,
    #[error("provider key enrollment requires authenticated NATS and OpenBao over TLS")]
    Transport,
    #[error("could not load the custody configuration")]
    Configuration,
    #[error("tenant ownership or the exact provider release policy is missing")]
    Denied,
    #[error("supply one bounded bearer value through a pipe")]
    Input,
    #[error("the protected credential history is unavailable")]
    History,
    #[error("provider key enrollment requires a new credential slot")]
    Occupied,
    #[error("could not authenticate the custody writer")]
    Writer,
    #[error("credential write unconfirmed; check the enrollment with show before recovery")]
    Unconfirmed,
    #[error("no active initial credential matches this plan")]
    Inactive,
}

use ProviderKeyError as Error;

impl ProviderKeyCommand {
    pub async fn run(&self, args: &ServiceArgs) -> Result<String, Error> {
        let plan = match self {
            Self::Serve { access } => {
                let config = writer_config(args)?;
                endpoint::run(config, access.clone()).await?;
                return Ok(String::new());
            }
            Self::Plan {
                tenant,
                project,
                endpoint,
            } => return Plan::generate(tenant, project, *endpoint),
            Self::Policy { plan } => return Plan::load(plan)?.policy_document(),
            Self::Enroll { plan } | Self::Show { plan } => Plan::load(plan)?,
        };
        let config = writer_config(args)?;
        let owners =
            StaticTenantOwners::load(&config.tenant_owners_file, &SystemFs).map_err(|_| Error::Configuration)?;
        let policies =
            StaticReleasePolicies::load(&config.release_policies_file, &SystemFs).map_err(|_| Error::Configuration)?;
        let authorized = plan.authorize(&owners, &policies)?;
        let client = trogon_nats::connect_once(&config.nats, config.nats.auth.clone(), NATS_CONNECT_TIMEOUT)
            .await
            .map_err(|_| Error::History)?;
        let history = History::open(async_nats::jetstream::new(client)).await?;
        if matches!(self, Self::Enroll { .. }) {
            if std::io::stdin().is_terminal() {
                return Err(Error::Input);
            }
            let store = login_writer(&config).await?;
            let value = read_key(std::io::stdin().lock())?;
            history.enroll(&authorized, &store, value).await?;
        }
        history.active_entry(&authorized).await
    }
}

async fn login_writer(config: &ServiceConfig) -> Result<OpenBaoSecretStore, Error> {
    let role = OpenBaoAppRole::from_secret_id_file(
        &config.openbao_role_id,
        &config.openbao_secret_id_file,
        Arc::new(SystemFs),
    )
    .map_err(|_| Error::Writer)?;
    let ca_pem = config.openbao_ca_pem(&SystemFs).map_err(|_| Error::Writer)?;
    OpenBaoSecretStore::login_with_ca(
        config.openbao_address.as_str(),
        OpenBaoTransport::TlsRequired,
        config.openbao_mount.clone(),
        role,
        ca_pem.as_deref(),
    )
    .await
    .map_err(|_| Error::Writer)
}

fn writer_config(args: &ServiceArgs) -> Result<ServiceConfig, Error> {
    let config = ServiceConfig::resolve(args, &SystemEnv, &SystemFs).map_err(|_| Error::Configuration)?;
    let Ok(NatsTls::Enabled { client_cert, .. }) = &config.nats.tls else {
        return Err(Error::Transport);
    };
    if (matches!(config.nats.auth, NatsAuth::None) && client_cert.is_none())
        || config.openbao_address.transport() != OpenBaoTransport::TlsRequired
    {
        return Err(Error::Transport);
    }
    Ok(config)
}

fn read_key(input: impl Read) -> Result<SecretString, Error> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_BYTES + 3));
    input
        .take((MAX_BYTES + 3) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Input)?;
    let raw = std::str::from_utf8(&bytes).map_err(|_| Error::Input)?;
    let value = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(raw);
    if value.len() > MAX_BYTES || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::Input);
    }
    SecretString::new(value).map_err(|_| Error::Input)
}

/// Enroll a plan with the checks `provider-key enroll` runs, for tests whose
/// NATS and OpenBao the command refuses because they do not serve TLS.
#[cfg(feature = "test-support")]
pub async fn enroll_planned(
    context: &async_nats::jetstream::Context,
    store: &impl trogon_secret_store::StaticSecretStore,
    plan: &std::path::Path,
    owners: &StaticTenantOwners,
    policies: &StaticReleasePolicies,
    value: SecretString,
) -> Result<trogon_credential_domain::CredentialKey, ProviderKeyError> {
    let authorized = Plan::load(plan)?.authorize(owners, policies)?;
    History::open(context.clone())
        .await?
        .enroll(&authorized, store, value)
        .await?;
    Ok(authorized.key)
}

/// Enroll a fixture through the real writer and return the matching release policy.
#[cfg(feature = "test-support")]
#[allow(clippy::expect_used, reason = "Invalid fixture inputs must fail the calling test")]
pub async fn enroll_static(
    context: &async_nats::jetstream::Context,
    store: &trogon_secret_store::InMemorySecretStore,
    tenant: &crate::TenantAccount,
    owner: &trogon_credential_domain::CredentialOwnerId,
    host: &str,
    value: SecretString,
) -> (trogon_credential_domain::CredentialKey, StaticReleasePolicies, History) {
    let endpoint = [
        ProviderEndpoint::OpenAi,
        ProviderEndpoint::BedrockUsEast1,
        ProviderEndpoint::AnthropicMessages,
        ProviderEndpoint::GoogleGemini,
        ProviderEndpoint::GoogleVertex,
    ]
    .into_iter()
    .find(|endpoint| endpoint.host() == host)
    .expect("reviewed fixture host");
    let plan = Plan::from_approval(tenant.as_str(), owner.as_str(), &"A".repeat(43), endpoint);
    let (_, key) = plan.identity().expect("valid fixture plan");
    let (_, policy) = endpoint
        .release_policy(&key)
        .into_policy()
        .expect("valid fixture policy");
    let policies = StaticReleasePolicies::new().with_static_policy(key.clone(), policy);
    let owners = StaticTenantOwners::new().with_owner(tenant.clone(), owner.clone());
    let slot = plan.authorize(&owners, &policies).expect("authorized fixture");
    context
        .get_or_create_stream(async_nats::jetstream::stream::Config {
            name: constants::STREAM.to_owned(),
            subjects: vec![constants::SUBJECTS.to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .expect("fixture stream");
    let history = History::open(context.clone()).await.expect("protected fixture history");
    history
        .enroll(&slot, store, value)
        .await
        .expect("confirmed fixture enrollment");
    (key, policies, history)
}
