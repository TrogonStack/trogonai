//! The Agent Vault runtime binding config a lease proxy daemon is started with.
//!
//! The worker holds the parts that do not depend on a lease (the vault NATS server, its credentials file, the OpenBao
//! address, and the NAME of the worker environment variable holding the OpenBao token). The lease supplies the rest:
//! the session id and the inject hosts come from two reserved keys of the lease spec's environment, and the lease id
//! is the lease's own. A lease without a session id runs a proxy with no vault responder.
//!
//! The token value is never in this config. It is read by name when the proxy command is built and travels to the
//! daemon in its environment only, never in argv.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Context;
use tokio::process::Command;
use trogon_sandbox_contract::LeaseId;
use trogon_std::env::ReadEnv;

pub use trogon_sandbox_protocol::{VAULT_INJECT_HOSTS_ENV, VAULT_SESSION_ID_ENV};

const NATS_URL: &str = "EGRESS_PROXY_VAULT_BINDING_NATS_URL";
const NATS_CREDS_FILE: &str = "EGRESS_PROXY_VAULT_BINDING_NATS_CREDS_FILE";
const SESSION_ID: &str = "EGRESS_PROXY_VAULT_BINDING_SESSION_ID";
const LEASE_ID: &str = "EGRESS_PROXY_VAULT_BINDING_LEASE_ID";
const INJECT_HOSTS: &str = "EGRESS_PROXY_VAULT_BINDING_INJECT_HOSTS";
const OPENBAO_ADDR: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_ADDR";
const OPENBAO_TOKEN: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_TOKEN";
const OPENBAO_ALLOW_PLAINTEXT: &str = "EGRESS_PROXY_VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT";

/// What the worker is configured with for the vault runtime binding. Holds no secret.
#[derive(Debug, Clone)]
pub struct VaultBindingWorkerConfig {
    pub nats_url: String,
    pub nats_creds_file: Option<PathBuf>,
    pub openbao_addr: String,
    pub openbao_allow_plaintext: bool,
    /// The name of the worker environment variable holding the OpenBao token.
    pub openbao_token_env: String,
}

/// The vault binding one lease proxy is started with.
#[derive(Debug, Clone)]
pub struct VaultBindingEndpoint {
    worker: VaultBindingWorkerConfig,
    session_id: String,
    lease_id: String,
    inject_hosts: Vec<String>,
}

impl VaultBindingWorkerConfig {
    /// Fails when the token variable is not set, so a misconfigured worker stops at start rather than at its first lease.
    pub fn ensure_token_is_set(&self, env: &impl ReadEnv) -> anyhow::Result<()> {
        anyhow::ensure!(
            env.var(&self.openbao_token_env).is_ok_and(|token| !token.is_empty()),
            "the vault binding token variable {} is not set",
            self.openbao_token_env
        );
        Ok(())
    }

    /// The binding for a lease: `None` when the lease names no session. A session without inject hosts, or inject hosts
    /// without a session, is refused.
    pub fn endpoint_for(
        &self,
        spec_env: &BTreeMap<String, String>,
        lease_id: &LeaseId,
    ) -> anyhow::Result<Option<VaultBindingEndpoint>> {
        let session = spec_env.get(VAULT_SESSION_ID_ENV).filter(|value| !value.is_empty());
        let hosts = spec_env.get(VAULT_INJECT_HOSTS_ENV).filter(|value| !value.is_empty());
        let (session_id, hosts) = match (session, hosts) {
            (None, None) => return Ok(None),
            (Some(session), Some(hosts)) => (session, hosts),
            (Some(_), None) => anyhow::bail!("{VAULT_SESSION_ID_ENV} needs {VAULT_INJECT_HOSTS_ENV}"),
            (None, Some(_)) => anyhow::bail!("{VAULT_INJECT_HOSTS_ENV} needs {VAULT_SESSION_ID_ENV}"),
        };
        let inject_hosts: Vec<String> = hosts
            .split(',')
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(str::to_owned)
            .collect();
        anyhow::ensure!(!inject_hosts.is_empty(), "{VAULT_INJECT_HOSTS_ENV} names no host");
        Ok(Some(VaultBindingEndpoint {
            worker: self.clone(),
            session_id: session_id.clone(),
            lease_id: lease_id.as_str().to_owned(),
            inject_hosts,
        }))
    }
}

/// The vault binding of a lease on a worker that may or may not be configured for one: the endpoint when it is, none
/// when the lease asks for nothing, and a refusal when the lease asks and the worker is not configured. Both the Unix
/// and the Windows worker resolve a lease through this.
pub fn resolve_for_lease(
    config: Option<&VaultBindingWorkerConfig>,
    spec_env: &BTreeMap<String, String>,
    lease_id: &LeaseId,
) -> anyhow::Result<Option<VaultBindingEndpoint>> {
    match config {
        Some(config) => config.endpoint_for(spec_env, lease_id),
        None => {
            refuse_unconfigured(spec_env)?;
            Ok(None)
        }
    }
}

/// Refuses a lease that has a vault binding but whose egress route runs no lease proxy, since the binding lives in
/// the proxy's responder. `route` says what the route is, for the message.
pub fn require_lease_proxy(vault: Option<&VaultBindingEndpoint>, proxy_runs: bool, route: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        vault.is_none() || proxy_runs,
        "an Agent Vault runtime binding needs the lease proxy, which {route} does not run"
    );
    Ok(())
}

/// Refuses a lease that asks for a vault binding on a worker that is not configured for one, rather than starting it
/// without the binding.
pub fn refuse_unconfigured(spec_env: &BTreeMap<String, String>) -> anyhow::Result<()> {
    anyhow::ensure!(
        !trogon_sandbox_protocol::requests_vault_binding(spec_env),
        "the lease asks for an Agent Vault runtime binding but this worker has no vault binding configured"
    );
    Ok(())
}

/// The worker's vault binding command line flags, shared by the Unix and the Windows worker binaries. Turned on by
/// `--vault-binding-nats-url`; every other flag needs it.
#[derive(Debug, Clone, clap::Args)]
pub struct VaultBindingArgs {
    /// NATS server the egress proxy's Agent Vault responder listens on. Turns the vault runtime binding on.
    #[arg(long, env = "SANDBOX_VAULT_BINDING_NATS_URL")]
    pub vault_binding_nats_url: Option<String>,
    #[arg(
        long,
        env = "SANDBOX_VAULT_BINDING_NATS_CREDS_FILE",
        requires = "vault_binding_nats_url"
    )]
    pub vault_binding_nats_creds_file: Option<PathBuf>,
    #[arg(
        long,
        env = "SANDBOX_VAULT_BINDING_OPENBAO_ADDR",
        requires = "vault_binding_nats_url"
    )]
    pub vault_binding_openbao_addr: Option<String>,
    #[arg(
        long,
        env = "SANDBOX_VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT",
        requires = "vault_binding_nats_url",
        default_value_t = false
    )]
    pub vault_binding_openbao_allow_plaintext: bool,
    /// The NAME of the environment variable holding the OpenBao token. The token itself is never a flag.
    #[arg(
        long,
        env = "SANDBOX_VAULT_BINDING_OPENBAO_TOKEN_ENV",
        requires = "vault_binding_nats_url"
    )]
    pub vault_binding_openbao_token_env: Option<String>,
}

impl VaultBindingArgs {
    /// The worker config, when `--vault-binding-nats-url` turns it on. Refuses to start without the other settings it
    /// needs or without the token variable set.
    pub fn into_config(&self, env: &impl ReadEnv) -> anyhow::Result<Option<VaultBindingWorkerConfig>> {
        let Some(nats_url) = self.vault_binding_nats_url.clone() else {
            return Ok(None);
        };
        let config = VaultBindingWorkerConfig {
            nats_url,
            nats_creds_file: self.vault_binding_nats_creds_file.clone(),
            openbao_addr: self
                .vault_binding_openbao_addr
                .clone()
                .context("--vault-binding-openbao-addr is required with --vault-binding-nats-url")?,
            openbao_allow_plaintext: self.vault_binding_openbao_allow_plaintext,
            openbao_token_env: self
                .vault_binding_openbao_token_env
                .clone()
                .context("--vault-binding-openbao-token-env is required with --vault-binding-nats-url")?,
        };
        config.ensure_token_is_set(env)?;
        Ok(Some(config))
    }
}

impl VaultBindingEndpoint {
    /// Sets the daemon's vault variables. The token is read from the worker's environment by name and goes to the
    /// child as an environment variable only.
    pub(super) fn apply(&self, command: &mut Command, env: &impl ReadEnv) -> anyhow::Result<()> {
        let token = env
            .var(&self.worker.openbao_token_env)
            .ok()
            .filter(|token| !token.is_empty())
            .with_context(|| {
                format!(
                    "the vault binding token variable {} is not set",
                    self.worker.openbao_token_env
                )
            })?;
        command
            .env(NATS_URL, &self.worker.nats_url)
            .env(SESSION_ID, &self.session_id)
            .env(LEASE_ID, &self.lease_id)
            .env(INJECT_HOSTS, self.inject_hosts.join(","))
            .env(OPENBAO_ADDR, &self.worker.openbao_addr)
            .env(OPENBAO_TOKEN, token);
        if let Some(creds) = &self.worker.nats_creds_file {
            command.env(NATS_CREDS_FILE, creds);
        }
        if self.worker.openbao_allow_plaintext {
            command.env(OPENBAO_ALLOW_PLAINTEXT, "true");
        }
        Ok(())
    }
}
