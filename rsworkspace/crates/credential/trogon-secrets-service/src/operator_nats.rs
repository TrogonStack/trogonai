//! Shared operator NATS identity loading for maintenance commands.
//!
//! Operator commands never inherit release-service auth from `--config`,
//! ambient `NATS_*` variables, or the global `--nats-*` flags. They require an
//! explicit TOML file with a `tls://` URL, an absolute credentials-file path,
//! and an optional absolute CA path.

use serde::Deserialize;
use trogon_nats::{Location, NatsAuth, NatsConfig, NatsTls};
use trogon_std::env::ReadEnv;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OperatorNatsWire {
    url: String,
    creds: String,
    ca: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum OperatorNatsError {
    #[error("could not read the operator NATS file")]
    Read(#[source] std::io::Error),
    #[error("invalid operator NATS file")]
    Parse,
    #[error("operator NATS requires an explicit NATS endpoint")]
    MissingNatsServer,
    #[error("operator NATS requires authenticated TLS credentials")]
    Authority,
}

pub(crate) fn load_operator_nats(path: &std::path::Path, env: &impl ReadEnv) -> Result<NatsConfig, OperatorNatsError> {
    let input = std::fs::read_to_string(path).map_err(OperatorNatsError::Read)?;
    let wire: OperatorNatsWire = toml::from_str(&input).map_err(|_| OperatorNatsError::Parse)?;
    operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), env)
}

/// Builds operator NATS config from the command's own file only.
///
/// Refuses empty servers, credentials that are not a credentials-file path,
/// TLS disabled by ambient `NATS_TLS_DISABLED`, and any unauthenticated
/// connection. Does not read release-service NATS settings from the
/// environment or a service config file.
pub(crate) fn operator_nats<E: ReadEnv>(
    url: &str,
    creds: &str,
    ca: Option<&str>,
    env: &E,
) -> Result<NatsConfig, OperatorNatsError> {
    if url.split(',').any(|server| server.trim().is_empty()) {
        return Err(OperatorNatsError::MissingNatsServer);
    }
    let servers: Vec<_> = url.split(',').map(str::trim).map(str::to_owned).collect();
    if servers
        .iter()
        .any(|server| server.contains(['@', '?', '#']) || !server.starts_with("tls://"))
        || env.var("NATS_TLS_DISABLED").is_ok_and(|value| !value.is_empty())
    {
        return Err(OperatorNatsError::Authority);
    }
    let file = |value: &str| match Location::parse(value) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => Err(OperatorNatsError::Authority),
    };
    Ok(NatsConfig {
        servers,
        auth: NatsAuth::Credentials(file(creds)?),
        tls: Ok(NatsTls::Enabled {
            ca: ca.map(file).transpose()?,
            client_cert: None,
        }),
    })
}

#[cfg(test)]
mod tests {
    use trogon_nats::NatsAuth;
    use trogon_std::env::InMemoryEnv;

    use super::*;

    #[test]
    fn operator_nats_requires_credentials_file_and_tls() {
        let env = InMemoryEnv::new();
        let config = operator_nats(
            "tls://nats.internal:4222",
            "file:///etc/trogon/operator.creds",
            Some("file:///etc/trogon/nats-ca.pem"),
            &env,
        )
        .expect("authenticated TLS operator config");
        assert!(matches!(config.auth, NatsAuth::Credentials(_)));
        assert!(matches!(config.tls, Ok(NatsTls::Enabled { .. })));

        let env = InMemoryEnv::new();
        env.set("NATS_TLS_DISABLED", "yes");
        let error = operator_nats(
            "nats://nats.internal:4222",
            "file:///etc/trogon/operator.creds",
            None,
            &env,
        )
        .unwrap_err();
        assert!(matches!(error, OperatorNatsError::Authority));

        let env = InMemoryEnv::new();
        let error = operator_nats("tls://nats.internal:4222", "op://vault/item/field", None, &env).unwrap_err();
        assert!(matches!(error, OperatorNatsError::Authority));
    }

    #[test]
    fn ambient_release_nats_env_is_not_used_as_operator_authority() {
        let env = InMemoryEnv::new();
        env.set("NATS_URL", "nats://ambient-release:4222");
        env.set("NATS_CREDS", "/etc/trogon/release.creds");
        env.set("NATS_CA", "/etc/trogon/release-ca.pem");

        let error = operator_nats("", "/etc/trogon/operator.creds", None, &env).unwrap_err();
        assert!(matches!(error, OperatorNatsError::MissingNatsServer));

        let error = operator_nats("tls://nats.internal:4222", "", None, &env).unwrap_err();
        assert!(matches!(error, OperatorNatsError::Authority));
    }

    #[test]
    fn operator_does_not_inherit_trust_roots_or_credentials() {
        let env = InMemoryEnv::new();
        env.set("NATS_CA", "/etc/release/ca.pem");
        env.set("NATS_CERT", "/etc/release/cert.pem");
        env.set("NATS_KEY", "/etc/release/key.pem");
        env.set("NATS_CREDS", "/etc/release/client.creds");
        let path = "/etc/operator/client.creds";
        let config = operator_nats("tls://operator.internal:4222", path, None, &env).unwrap();
        assert!(matches!(config.auth, NatsAuth::Credentials(Location::Path(p)) if p == std::path::Path::new(path)));
        assert!(matches!(
            config.tls,
            Ok(NatsTls::Enabled {
                ca: None,
                client_cert: None
            })
        ));
        for endpoint in ["tls://user@localhost:4222", "tls://host:4222?token", "nats://host:4222"] {
            assert!(operator_nats(endpoint, path, None, &env).is_err());
        }
        assert!(operator_nats("tls://operator.internal:4222", "relative.creds", None, &env).is_err());
    }

    #[test]
    fn missing_operator_nats_file_is_refused_without_connecting() {
        let path = std::path::PathBuf::from("/tmp/trogon-missing-operator-nats.toml");
        let error = load_operator_nats(&path, &InMemoryEnv::new()).unwrap_err();
        assert!(matches!(error, OperatorNatsError::Read(_)));
    }

    #[test]
    fn incomplete_operator_nats_file_is_refused() {
        assert!(
            toml::from_str::<OperatorNatsWire>(r#"url = "tls://nats.internal:4222""#).is_err(),
            "creds field is required"
        );

        let wire: OperatorNatsWire = toml::from_str(
            r#"
url = "tls://nats.internal:4222"
creds = ""
"#,
        )
        .expect("empty creds still parse");
        let error = operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), &InMemoryEnv::new()).unwrap_err();
        assert!(matches!(error, OperatorNatsError::Authority));
    }
}
