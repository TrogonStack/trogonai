//! Operator-only enrollment. Only the custody process receives the submitted value.
mod history;
mod plan;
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
use history::History;
use plan::Plan;

#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum ProviderKeyCommand {
    /// Generate a non-secret plan for one new OpenAI key.
    Plan {
        #[arg(long)]
        tenant: String,
        #[arg(long)]
        project: String,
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
    #[error("tenant ownership or the exact OpenAI release policy is missing")]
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
            Self::Plan { tenant, project } => return Plan::generate(tenant, project),
            Self::Policy { plan } => return Plan::load(plan)?.policy_document(),
            Self::Enroll { plan } | Self::Show { plan } => Plan::load(plan)?,
        };
        let config = ServiceConfig::resolve(args, &SystemEnv, &SystemFs).map_err(|_| Error::Configuration)?;
        let Ok(NatsTls::Enabled { client_cert, .. }) = &config.nats.tls else {
            return Err(Error::Transport);
        };
        if (matches!(config.nats.auth, NatsAuth::None) && client_cert.is_none())
            || config.openbao_address.transport() != OpenBaoTransport::TlsRequired
        {
            return Err(Error::Transport);
        }
        let owners =
            StaticTenantOwners::load(&config.tenant_owners_file, &SystemFs).map_err(|_| Error::Configuration)?;
        let policies =
            StaticReleasePolicies::load(&config.release_policies_file, &SystemFs).map_err(|_| Error::Configuration)?;
        let authorized = plan.authorize(&owners, &policies)?;
        let client = trogon_nats::connect_once(&config.nats, config.nats.auth.clone(), NATS_CONNECT_TIMEOUT)
            .await
            .map_err(|_| Error::History)?;
        let history = History::open(async_nats::jetstream::new(client), config.credential_stream.as_str()).await?;
        if matches!(self, Self::Enroll { .. }) {
            if std::io::stdin().is_terminal() {
                return Err(Error::Input);
            }
            let role = OpenBaoAppRole::from_secret_id_file(
                &config.openbao_role_id,
                &config.openbao_secret_id_file,
                Arc::new(SystemFs),
            )
            .map_err(|_| Error::Writer)?;
            let store = OpenBaoSecretStore::login(
                config.openbao_address.as_str(),
                OpenBaoTransport::TlsRequired,
                config.openbao_mount,
                role,
            )
            .await
            .map_err(|_| Error::Writer)?;
            let value = read_key(std::io::stdin().lock())?;
            history.enroll(&authorized, &store, value).await?;
        }
        history.active_entry(&authorized).await
    }
}

fn read_key(input: impl Read) -> Result<SecretString, Error> {
    const MAX_BYTES: usize = 4096;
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
