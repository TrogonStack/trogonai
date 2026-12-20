//! The Agent Vault runtime binding, as the daemon reads it from the environment and starts it.
//!
//! Off unless [`VAULT_BINDING_NATS_URL_ENV_VAR`] is set. When it is set, every other variable it needs must be set
//! too and any failure to start is an error, never a silent skip. The responders need the `vault-binding` cargo
//! feature; a build without it refuses the configuration instead of ignoring it.

use std::io;
use std::path::PathBuf;

use trogon_sandbox_contract::{DomainPattern, InjectHosts, LeaseId};

use super::ViolationEventsConfig;
use super::constants::{
    VAULT_BINDING_INJECT_HOSTS_ENV_VAR, VAULT_BINDING_LEASE_ID_ENV_VAR, VAULT_BINDING_NATS_CREDS_FILE_ENV_VAR,
    VAULT_BINDING_NATS_URL_ENV_VAR, VAULT_BINDING_OPENBAO_ADDR_ENV_VAR, VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT_ENV_VAR,
    VAULT_BINDING_OPENBAO_TOKEN_ENV_VAR, VAULT_BINDING_SESSION_ID_ENV_VAR, VIOLATION_LEASE_ID_ENV_VAR,
};

const DEPENDENT_VARS: [&str; 7] = [
    VAULT_BINDING_NATS_CREDS_FILE_ENV_VAR,
    VAULT_BINDING_SESSION_ID_ENV_VAR,
    VAULT_BINDING_LEASE_ID_ENV_VAR,
    VAULT_BINDING_INJECT_HOSTS_ENV_VAR,
    VAULT_BINDING_OPENBAO_ADDR_ENV_VAR,
    VAULT_BINDING_OPENBAO_TOKEN_ENV_VAR,
    VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT_ENV_VAR,
];

/// Holds no secret: the OpenBao token is read by name when the responder starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VaultBindingConfig {
    pub(super) nats_url: String,
    pub(super) nats_creds_file: Option<PathBuf>,
    pub(super) session_id: String,
    pub(super) lease_id: LeaseId,
    pub(super) inject_hosts: InjectHosts,
    pub(super) openbao_addr: String,
    pub(super) openbao_allow_plaintext: bool,
}

impl VaultBindingConfig {
    pub(super) fn from_env(
        get_env: &impl Fn(&str) -> Option<String>,
        events: Option<&ViolationEventsConfig>,
    ) -> Result<Option<Self>, String> {
        let Some(nats_url) = get_env(VAULT_BINDING_NATS_URL_ENV_VAR) else {
            if let Some(stray) = DEPENDENT_VARS.iter().find(|name| get_env(name).is_some()) {
                return Err(format!("{stray} needs {VAULT_BINDING_NATS_URL_ENV_VAR}"));
            }
            return Ok(None);
        };
        let require = |name: &str| {
            get_env(name).ok_or_else(|| format!("{name} must be set with {VAULT_BINDING_NATS_URL_ENV_VAR}"))
        };
        let session_id = require(VAULT_BINDING_SESSION_ID_ENV_VAR)?;
        if session_id.is_empty() {
            return Err(format!("{VAULT_BINDING_SESSION_ID_ENV_VAR} must not be empty"));
        }
        let lease_id = match get_env(VAULT_BINDING_LEASE_ID_ENV_VAR) {
            Some(lease) => LeaseId::new(lease),
            None => events.map(|events| events.lease_id.clone()).ok_or_else(|| {
                format!("{VAULT_BINDING_LEASE_ID_ENV_VAR} or {VIOLATION_LEASE_ID_ENV_VAR} must be set")
            })?,
        };
        let hosts = require(VAULT_BINDING_INJECT_HOSTS_ENV_VAR)?
            .split(',')
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(|host| DomainPattern::new(host).map_err(|err| format!("{VAULT_BINDING_INJECT_HOSTS_ENV_VAR}: {err}")))
            .collect::<Result<Vec<_>, _>>()?;
        let inject_hosts =
            InjectHosts::new(hosts).map_err(|err| format!("{VAULT_BINDING_INJECT_HOSTS_ENV_VAR}: {err}"))?;
        let openbao_addr = require(VAULT_BINDING_OPENBAO_ADDR_ENV_VAR)?;
        if get_env(VAULT_BINDING_OPENBAO_TOKEN_ENV_VAR).is_none() {
            return Err(format!(
                "{VAULT_BINDING_OPENBAO_TOKEN_ENV_VAR} must be set with {VAULT_BINDING_NATS_URL_ENV_VAR}"
            ));
        }
        let openbao_allow_plaintext = match get_env(VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT_ENV_VAR).as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(other) => {
                return Err(format!(
                    "{VAULT_BINDING_OPENBAO_ALLOW_PLAINTEXT_ENV_VAR} must be \"true\" or \"false\" (got \"{other}\")"
                ));
            }
        };
        Ok(Some(Self {
            nats_url,
            nats_creds_file: get_env(VAULT_BINDING_NATS_CREDS_FILE_ENV_VAR).map(PathBuf::from),
            session_id,
            lease_id,
            inject_hosts,
            openbao_addr,
            openbao_allow_plaintext,
        }))
    }

    /// Connects, opens the secret store and starts both responders. Every failure is an error.
    #[cfg(feature = "vault-binding")]
    pub(super) async fn start(
        &self,
        substitution: trogon_sandbox_egress_proxy::secret_substitution::SecretSubstitution,
        get_env: &impl Fn(&str) -> Option<String>,
    ) -> io::Result<()> {
        use std::sync::Arc;

        use trogon_sandbox_egress_proxy::runtime_binding::RuntimeBindings;
        use trogon_sandbox_egress_proxy::runtime_environment::RuntimeEnvironmentResponder;
        use trogon_sandbox_egress_proxy::vault_binding::{BindTarget, CredentialStoreSource, VaultBindingResponder};
        use trogon_secret_store::{OpenBaoSecretStore, OpenBaoTransport};

        let token = get_env(VAULT_BINDING_OPENBAO_TOKEN_ENV_VAR)
            .ok_or_else(|| io::Error::other(format!("{VAULT_BINDING_OPENBAO_TOKEN_ENV_VAR} must be set")))?;
        let transport = if self.openbao_allow_plaintext {
            OpenBaoTransport::PlaintextAllowed
        } else {
            OpenBaoTransport::TlsRequired
        };
        let store = OpenBaoSecretStore::new(&self.openbao_addr, token, transport)
            .map_err(|err| io::Error::other(format!("vault binding secret store configuration: {err}")))?;
        let client =
            trogon_sandbox_protocol::nats_connect::connect_persistent(&self.nats_url, self.nats_creds_file.as_deref())
                .await
                .map_err(|err| {
                    io::Error::other(format!(
                        "failed to connect for vault binding at {}: {err}",
                        trogon_sandbox_protocol::nats_connect::redact_server_userinfo(&self.nats_url)
                    ))
                })?;
        let bindings = Arc::new(RuntimeBindings::new(substitution, self.inject_hosts.clone()));
        Arc::new(VaultBindingResponder::new(
            Arc::clone(&bindings),
            CredentialStoreSource::new(store),
            BindTarget::new(self.session_id.clone(), self.lease_id.clone()),
        ))
        .start(client.clone())
        .await
        .map_err(|err| io::Error::other(format!("vault binding responder did not start: {err}")))?;
        RuntimeEnvironmentResponder::new(bindings, self.lease_id.clone())
            .start(client)
            .await
            .map_err(|err| io::Error::other(format!("runtime environment responder did not start: {err}")))?;
        tracing::info!(lease = %self.lease_id.as_str(), "vault runtime binding is serving");
        Ok(())
    }

    #[cfg(not(feature = "vault-binding"))]
    pub(super) async fn start(
        &self,
        _substitution: trogon_sandbox_egress_proxy::secret_substitution::SecretSubstitution,
        _get_env: &impl Fn(&str) -> Option<String>,
    ) -> io::Result<()> {
        Err(io::Error::other(format!(
            "{VAULT_BINDING_NATS_URL_ENV_VAR} is set but this build lacks the vault-binding feature"
        )))
    }
}

#[cfg(test)]
mod tests;
