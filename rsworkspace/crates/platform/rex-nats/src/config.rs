//! TOML, environment, and CLI configuration for the Rex adapter.
//!
//! The host alias and Rex socket are required. NATS settings follow the
//! shared precedence: defaults, file, environment, then CLI. TLS cannot be
//! disabled by a file or CLI flag; only `NATS_TLS_DISABLED` read from the
//! environment controls it, matching the rest of the platform.

use std::path::{Path, PathBuf};

use confique::Config;
use serde::Deserialize;
use trogon_nats::NatsConfig;
use trogon_service_config::{NatsArgsError, NatsConfigSection, RuntimeConfigArgs, load_config, resolve_nats};
use trogon_std::env::ReadEnv;

use crate::authorizer::{Grant, GrantParseError, GrantSet};
use crate::subjects::{HostAlias, SubjectError};

#[derive(Debug, Clone, Config)]
#[config(layer_attr(serde(deny_unknown_fields)))]
pub struct RexNatsConfig {
    #[config(nested)]
    pub nats: NatsConfigSection,
    #[config(env = "REX_HOST_ALIAS")]
    pub host_alias: Option<String>,
    #[config(env = "REX_SOCKET")]
    pub rex_socket: Option<PathBuf>,
    #[config(default = [])]
    pub grants: Vec<GrantConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantConfig {
    pub principal: String,
    pub method: String,
    pub target: String,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub host_alias: HostAlias,
    pub rex_socket: PathBuf,
    pub nats: NatsConfig,
    pub grants: GrantSet,
}

impl Settings {
    pub fn load<E: ReadEnv>(args: &RuntimeConfigArgs, env: &E) -> Result<Self, ConfigError> {
        let file: RexNatsConfig = load_config(args.config.as_deref()).map_err(ConfigError::Load)?;
        let host_alias = file
            .host_alias
            .or_else(|| env.var("REX_HOST_ALIAS").ok())
            .ok_or(ConfigError::MissingHostAlias)?;
        let host_alias = HostAlias::new(host_alias).map_err(ConfigError::HostAlias)?;
        let rex_socket = file
            .rex_socket
            .or_else(|| env.var("REX_SOCKET").ok().map(PathBuf::from))
            .ok_or(ConfigError::MissingRexSocket)?;
        if rex_socket.as_os_str().is_empty() {
            return Err(ConfigError::EmptyRexSocket);
        }
        let nats = resolve_nats(&file.nats, &args.nats, env).map_err(ConfigError::Nats)?;
        let grants = file
            .grants
            .iter()
            .enumerate()
            .map(|(index, grant)| {
                Grant::parse(&grant.principal, &grant.method, &grant.target).map_err(|source| ConfigError::Grant {
                    index: index + 1,
                    source,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            host_alias,
            rex_socket,
            nats,
            grants: GrantSet::new(grants),
        })
    }

    pub fn from_file<E: ReadEnv>(path: &Path, env: &E) -> Result<Self, ConfigError> {
        let args = RuntimeConfigArgs {
            config: Some(path.to_path_buf()),
            nats: Default::default(),
        };
        Self::load(&args, env)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to load configuration: {0}")]
    Load(#[source] confique::Error),
    #[error("REX_HOST_ALIAS is required and must be one token-safe host alias")]
    MissingHostAlias,
    #[error("REX_HOST_ALIAS is invalid: {0}")]
    HostAlias(#[from] SubjectError),
    #[error("REX_SOCKET is required and must point at the Rex Unix socket")]
    MissingRexSocket,
    #[error("REX_SOCKET must not be empty")]
    EmptyRexSocket,
    #[error("NATS configuration is invalid: {0}")]
    Nats(#[from] NatsArgsError),
    #[error("grant {index} is invalid: {source}")]
    Grant { index: usize, source: GrantParseError },
}

#[cfg(test)]
mod tests;
