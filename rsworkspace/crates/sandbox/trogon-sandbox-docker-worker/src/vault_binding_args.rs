//! The worker flags that give every egress sidecar the Agent Vault runtime binding.

use std::path::PathBuf;

use anyhow::Context as _;
use trogon_sandbox_providers::{OpenBaoToken, VaultBindingSidecarConfig};
use trogon_std::env::ReadEnv;

/// Off unless `--vault-binding-nats-url` is set. Mirrors the subprocess worker's flags.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct VaultBindingArgs {
    /// NATS server the egress proxy's Agent Vault responder listens on. Turns the vault runtime binding on.
    #[arg(long, env = "SANDBOX_VAULT_BINDING_NATS_URL")]
    pub vault_binding_nats_url: Option<String>,
    /// Credentials file for that NATS server. The sidecar sees it read-only, so it must be readable by uid 65531.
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
    /// The sidecar config, when `--vault-binding-nats-url` turns it on. Refuses to start without the other settings it
    /// needs or without the token variable set.
    pub fn sidecar_config(&self, env: &impl ReadEnv) -> anyhow::Result<Option<VaultBindingSidecarConfig>> {
        let Some(nats_url) = self.vault_binding_nats_url.clone() else {
            return Ok(None);
        };
        let openbao_addr = self
            .vault_binding_openbao_addr
            .clone()
            .context("--vault-binding-openbao-addr is required with --vault-binding-nats-url")?;
        let token_env = self
            .vault_binding_openbao_token_env
            .as_deref()
            .context("--vault-binding-openbao-token-env is required with --vault-binding-nats-url")?;
        let openbao_token = env
            .var(token_env)
            .ok()
            .and_then(OpenBaoToken::new)
            .with_context(|| format!("the vault binding token variable {token_env} is not set"))?;
        Ok(Some(VaultBindingSidecarConfig {
            nats_url,
            nats_creds_file: self.vault_binding_nats_creds_file.clone(),
            openbao_addr,
            openbao_allow_plaintext: self.vault_binding_openbao_allow_plaintext,
            openbao_token,
        }))
    }
}

#[cfg(test)]
mod tests;
