//! The Agent Vault runtime binding config an egress sidecar is started with.
//!
//! The worker holds the parts that do not depend on a lease: the vault NATS server, its credentials file, the OpenBao
//! address and the OpenBao token. The lease supplies the rest: the session id and the inject hosts come from two
//! reserved keys of the lease spec's environment, and the lease id is the lease's own. A lease without a session id
//! runs a sidecar with no vault responder.
//!
//! The token is held in [`OpenBaoToken`], which prints as `..`, and reaches the sidecar only as a container
//! environment variable. It is never a command argument and never a label. The NATS credentials file is bind-mounted
//! read-only, so the sidecar sees its path and not its contents.

use std::fmt;
use std::path::PathBuf;

use trogon_sandbox_contract::LeaseId;

use crate::docker::constants::DOCKER_HOST_ALIAS;
use crate::rewrite_loopback_host;

/// The lease spec environment key naming the Agent Vault session the lease serves.
pub const VAULT_SESSION_ID_ENV: &str = "TROGON_VAULT_SESSION_ID";
/// The lease spec environment key listing, comma-separated, the domain patterns a bound value may be substituted at.
pub const VAULT_INJECT_HOSTS_ENV: &str = "TROGON_VAULT_INJECT_HOSTS";

const NATS_URL: &str = "EGRESS_PROXY_VAULT_BINDING_NATS_URL";
const NATS_CREDS_FILE: &str = "EGRESS_PROXY_VAULT_BINDING_NATS_CREDS_FILE";
const SESSION_ID: &str = "EGRESS_PROXY_VAULT_BINDING_SESSION_ID";
const LEASE_ID: &str = "EGRESS_PROXY_VAULT_BINDING_LEASE_ID";
const INJECT_HOSTS: &str = "EGRESS_PROXY_VAULT_BINDING_INJECT_HOSTS";
const OPENBAO_ADDR: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_ADDR";
const OPENBAO_TOKEN: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_TOKEN";
const OPENBAO_ALLOW_PLAINTEXT: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT";

/// Where the NATS credentials file appears inside the egress sidecar.
pub(crate) const SIDECAR_VAULT_NATS_CREDS_PATH: &str = "/etc/sandbox-egress-proxy-vault-nats.creds";

/// Why a lease cannot get a vault binding.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VaultBindingError {
    #[error("{VAULT_SESSION_ID_ENV} needs {VAULT_INJECT_HOSTS_ENV}")]
    SessionWithoutHosts,
    #[error("{VAULT_INJECT_HOSTS_ENV} needs {VAULT_SESSION_ID_ENV}")]
    HostsWithoutSession,
    #[error("{VAULT_INJECT_HOSTS_ENV} names no host")]
    NoHosts,
    #[error("the lease asks for an Agent Vault runtime binding but this worker has no vault binding configured")]
    NotConfigured,
    #[error("an Agent Vault runtime binding needs the egress sidecar, which this network policy does not run")]
    NeedsSidecar,
    #[error("an Agent Vault runtime binding needs a lease id")]
    NeedsLeaseId,
    #[error("the vault binding credentials file path is not valid utf-8")]
    NonUtf8CredsPath,
}

/// The OpenBao token. Prints as `..`.
#[derive(Clone)]
pub struct OpenBaoToken(String);

impl OpenBaoToken {
    /// `None` for an empty token.
    pub fn new(token: impl Into<String>) -> Option<Self> {
        let token = token.into();
        (!token.is_empty()).then_some(Self(token))
    }
}

impl fmt::Debug for OpenBaoToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OpenBaoToken(..)")
    }
}

/// What the worker is configured with for the vault runtime binding.
#[derive(Debug, Clone)]
pub struct VaultBindingSidecarConfig {
    pub nats_url: String,
    pub nats_creds_file: Option<PathBuf>,
    pub openbao_addr: String,
    pub openbao_allow_plaintext: bool,
    pub openbao_token: OpenBaoToken,
}

/// The vault binding one lease's sidecar is started with: its environment variables and the bind mount of the NATS
/// credentials file. Debug prints no value.
pub(crate) struct VaultBindingEndpoint {
    env: Vec<String>,
    bind: Option<String>,
}

impl fmt::Debug for VaultBindingEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultBindingEndpoint")
            .field("variables", &self.env.len())
            .finish_non_exhaustive()
    }
}

impl VaultBindingEndpoint {
    pub(crate) fn env(&self) -> &[String] {
        &self.env
    }

    pub(crate) fn bind(&self) -> Option<&str> {
        self.bind.as_deref()
    }
}

impl VaultBindingSidecarConfig {
    /// The binding for a lease: `None` when the lease names no session. A session without inject hosts, or inject
    /// hosts without a session, is refused.
    pub(crate) fn endpoint_for(
        &self,
        spec_env: &std::collections::BTreeMap<String, String>,
        lease_id: Option<&LeaseId>,
    ) -> Result<Option<VaultBindingEndpoint>, VaultBindingError> {
        let session = spec_env.get(VAULT_SESSION_ID_ENV).filter(|value| !value.is_empty());
        let hosts = spec_env.get(VAULT_INJECT_HOSTS_ENV).filter(|value| !value.is_empty());
        let (session, hosts) = match (session, hosts) {
            (None, None) => return Ok(None),
            (Some(session), Some(hosts)) => (session, hosts),
            (Some(_), None) => return Err(VaultBindingError::SessionWithoutHosts),
            (None, Some(_)) => return Err(VaultBindingError::HostsWithoutSession),
        };
        let inject_hosts: Vec<&str> = hosts
            .split(',')
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .collect();
        if inject_hosts.is_empty() {
            return Err(VaultBindingError::NoHosts);
        }
        let lease_id = lease_id.ok_or(VaultBindingError::NeedsLeaseId)?;
        // The sidecar shares the workload's network namespace, so a loopback server is the sidecar's own loopback.
        let reach = |url: &str| rewrite_loopback_host(url, DOCKER_HOST_ALIAS);
        let mut env = vec![
            format!("{NATS_URL}={}", reach(&self.nats_url)),
            format!("{SESSION_ID}={session}"),
            format!("{LEASE_ID}={}", lease_id.as_str()),
            format!("{INJECT_HOSTS}={}", inject_hosts.join(",")),
            format!("{OPENBAO_ADDR}={}", reach(&self.openbao_addr)),
            format!("{OPENBAO_TOKEN}={}", self.openbao_token.0),
        ];
        if self.openbao_allow_plaintext {
            env.push(format!("{OPENBAO_ALLOW_PLAINTEXT}=true"));
        }
        let bind = match &self.nats_creds_file {
            Some(path) => {
                let path = path.to_str().ok_or(VaultBindingError::NonUtf8CredsPath)?;
                env.push(format!("{NATS_CREDS_FILE}={SIDECAR_VAULT_NATS_CREDS_PATH}"));
                Some(format!("{path}:{SIDECAR_VAULT_NATS_CREDS_PATH}:ro"))
            }
            None => None,
        };
        Ok(Some(VaultBindingEndpoint { env, bind }))
    }
}

/// Refuses a lease that asks for a vault binding on a worker that is not configured for one, rather than starting it
/// without the binding.
pub(crate) fn refuse_unconfigured(
    spec_env: &std::collections::BTreeMap<String, String>,
) -> Result<(), VaultBindingError> {
    if spec_env.contains_key(VAULT_SESSION_ID_ENV) || spec_env.contains_key(VAULT_INJECT_HOSTS_ENV) {
        return Err(VaultBindingError::NotConfigured);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
