//! Dedicated authenticated TLS reader for `TEAM_TOOL_OPERATIONS`.
//!
//! Loads only `TEAM_OPERATIONS_NATS_*` settings. Never falls back to ambient
//! worker `NATS_URL` / `NATS_CREDS` / `NATS_NKEY` as authority.

use std::time::Duration;

use anyhow::{Result, anyhow, bail, ensure};
use trogon_nats::constants::ENV_NATS_TLS_DISABLED;
use trogon_nats::{DottedNatsToken, Location, NKeySeed, NatsAuth, NatsConfig, NatsTls, connect_once_with_inbox_prefix};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_team_nats::ToolOperationInventory;

const URL: &str = "TEAM_OPERATIONS_NATS_URL";
const CREDS: &str = "TEAM_OPERATIONS_NATS_CREDS";
const NKEY: &str = "TEAM_OPERATIONS_NATS_NKEY";
const CA: &str = "TEAM_OPERATIONS_NATS_CA";
const INBOX_PREFIX: &str = "_INBOX.team_tool_reader";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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
mod tests {
    use super::*;
    use trogon_std::env::InMemoryEnv;

    fn env_with(pairs: &[(&str, &str)]) -> InMemoryEnv {
        let env = InMemoryEnv::new();
        for (key, value) in pairs {
            env.set(*key, *value);
        }
        env
    }

    #[test]
    fn loads_absolute_creds_under_enforced_tls() {
        let config = load(&env_with(&[
            (URL, "tls://operations.internal:4222"),
            (CREDS, "/etc/trogon/team-tool-reader.creds"),
        ]))
        .expect("dedicated credentials");
        assert_eq!(config.servers, vec!["tls://operations.internal:4222".to_owned()]);
        assert!(matches!(config.auth, NatsAuth::Credentials(Location::Path(ref path)) if path.is_absolute()));
        assert!(matches!(
            config.tls,
            Ok(NatsTls::Enabled {
                ca: None,
                client_cert: None
            })
        ));
    }

    #[test]
    fn allows_nats_scheme_with_nkey_and_optional_ca() {
        let config = load(&env_with(&[
            (URL, "nats://operations.internal:4222"),
            (NKEY, "/etc/trogon/team-tool-reader.nk"),
            (CA, "file:///etc/trogon/operations-ca.pem"),
        ]))
        .expect("nkey identity");
        assert_eq!(config.servers, vec!["nats://operations.internal:4222".to_owned()]);
        assert!(matches!(config.auth, NatsAuth::NKey(_)));
        assert!(matches!(
            config.tls,
            Ok(NatsTls::Enabled {
                ca: Some(Location::Path(ref path)),
                client_cert: None
            }) if path.is_absolute()
        ));
    }

    #[test]
    fn refuses_ambient_worker_credentials_as_authority() {
        let env = env_with(&[
            (URL, "tls://operations.internal:4222"),
            ("NATS_URL", "nats://worker.internal:4222"),
            ("NATS_CREDS", "/etc/trogon/worker.creds"),
            ("NATS_NKEY", "/etc/trogon/worker.nk"),
            ("NATS_CA", "/etc/trogon/worker-ca.pem"),
        ]);
        assert!(load(&env).is_err(), "ambient worker identity is not authority");
    }

    #[test]
    fn requires_url_and_exactly_one_auth_method() {
        assert!(load(&InMemoryEnv::new()).is_err());
        for invalid in ["env://NATS_NKEY", "relative.nk"] {
            assert!(load(&env_with(&[(URL, "tls://operations.internal:4222"), (NKEY, invalid)])).is_err());
        }
        assert!(
            load(&env_with(&[
                (URL, "tls://operations.internal:4222"),
                (CREDS, "/etc/trogon/reader.creds"),
                (NKEY, "/etc/trogon/reader.nk"),
            ]))
            .is_err()
        );
        assert!(load(&env_with(&[(URL, "tls://operations.internal:4222")])).is_err());
        assert!(
            load(&env_with(&[
                (URL, "tls://operations.internal:4222"),
                (CREDS, "relative.creds"),
            ]))
            .is_err()
        );
    }

    #[test]
    fn rejects_url_credentials_and_tls_disabling() {
        assert!(
            load(&env_with(&[
                (URL, "tls://reader@operations.internal:4222"),
                (CREDS, "/etc/trogon/reader.creds"),
            ]))
            .is_err()
        );
        assert!(
            load(&env_with(&[
                (URL, "nats://operations.internal:4222?query"),
                (CREDS, "/etc/trogon/reader.creds"),
            ]))
            .is_err()
        );
        assert!(
            load(&env_with(&[
                (URL, "http://operations.internal:4222"),
                (CREDS, "/etc/trogon/reader.creds"),
            ]))
            .is_err()
        );

        let env = env_with(&[
            (URL, "nats://operations.internal:4222"),
            (CREDS, "/etc/trogon/reader.creds"),
            (ENV_NATS_TLS_DISABLED, "1"),
        ]);
        assert!(load(&env).is_err());
    }
}
