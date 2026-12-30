//! Dedicated authenticated TLS reader for `TEAM_TOOL_OPERATIONS`.
//!
//! Loads only `TEAM_OPERATIONS_NATS_*` settings. Never falls back to ambient
//! worker `NATS_URL` / `NATS_CREDS` / `NATS_NKEY` as authority.

use anyhow::{Result, anyhow, bail, ensure};
use trogon_nats::constants::ENV_NATS_TLS_DISABLED;
use trogon_nats::{DottedNatsToken, Location, NKeySeed, NatsAuth, NatsConfig, NatsTls, connect_once_with_inbox_prefix};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_team_nats::ToolOperationInventory;

mod constants;
use constants::{CA, CONNECT_TIMEOUT, CREDS, INBOX_PREFIX, NKEY, URL};

/// Open a read-only `TEAM_TOOL_OPERATIONS` inventory over dedicated TLS credentials.
pub(super) async fn open() -> Result<ToolOperationInventory> {
    let config = load(&SystemEnv)?;
    let prefix = DottedNatsToken::new(INBOX_PREFIX).map_err(|_| anyhow!("invalid tool operations inbox"))?;
    let client = connect_once_with_inbox_prefix(&config, config.auth.clone(), CONNECT_TIMEOUT, &prefix)
        .await
        .map_err(|_| anyhow!("cannot connect to tool operations inventory"))?;
    let js = async_nats::jetstream::new(client);
    ToolOperationInventory::open(&js)
        .await
        .map_err(|_| anyhow!("cannot open tool operations inventory"))
}

fn load(env: &impl ReadEnv) -> Result<NatsConfig> {
    ensure!(
        optional(env, ENV_NATS_TLS_DISABLED)?.is_none(),
        "tool operations inventory refuses disabled TLS"
    );
    let url = required(env, URL)?;
    let mut servers = Vec::new();
    for server in url.split(',').map(str::trim) {
        let authority = server
            .strip_prefix("tls://")
            .or_else(|| server.strip_prefix("nats://"))
            .ok_or_else(|| anyhow!("invalid tool operations endpoint"))?;
        ensure!(
            !authority.is_empty()
                && !authority.contains(['@', '?', '#', '/'])
                && !authority.contains(char::is_whitespace),
            "invalid tool operations endpoint"
        );
        servers.push(server.to_owned());
    }
    let auth = match (optional(env, CREDS)?, optional(env, NKEY)?) {
        (Some(path), None) => NatsAuth::Credentials(absolute_file(&path)?),
        (None, Some(value)) => match NKeySeed::parse(&value) {
            Some(seed @ NKeySeed::Inline(_)) => NatsAuth::NKey(seed),
            Some(NKeySeed::File(Location::Path(path))) if path.is_absolute() => {
                NatsAuth::NKey(NKeySeed::File(Location::Path(path)))
            }
            _ => bail!("invalid inventory NKey source"),
        },
        _ => bail!("tool operations inventory requires exactly one of {CREDS} or {NKEY}"),
    };
    let ca = optional(env, CA)?.as_deref().map(absolute_file).transpose()?;
    Ok(NatsConfig {
        servers,
        auth,
        tls: Ok(NatsTls::Enabled { ca, client_cert: None }),
    })
}

fn required(env: &impl ReadEnv, name: &str) -> Result<String> {
    optional(env, name)?.ok_or_else(|| anyhow!("{name} is required"))
}

fn optional(env: &impl ReadEnv, name: &str) -> Result<Option<String>> {
    match env.var(name) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => bail!("{name} must be valid UTF-8"),
    }
}

fn absolute_file(raw: &str) -> Result<Location> {
    match Location::parse(raw) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => bail!("absolute file path required"),
    }
}

#[cfg(test)]
#[path = "operations_reader_tests.rs"]
mod tests;
