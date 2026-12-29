use anyhow::Context as _;
use std::path::PathBuf;

use trogon_nats::NatsAuth;
use trogon_std::env::InMemoryEnv;

use super::*;

#[test]
fn ambient_nats_env_is_not_used_as_operator_authority() -> Result<()> {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://ambient-team-host:4222");
    env.set("NATS_CREDS", "/etc/trogon/team-host.creds");
    env.set("NATS_CA", "/etc/trogon/team-host-ca.pem");
    let config = operator_nats("tls://owner.internal:4222", "/etc/trogon/operator.creds", None, &env)?;
    assert!(matches!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: None,
            client_cert: None
        })
    ));
    for endpoint in [
        "nats://owner.internal:4222",
        "tls://user@localhost:4222",
        "tls://owner.internal?token",
    ] {
        assert!(operator_nats(endpoint, "/etc/trogon/operator.creds", None, &env).is_err());
    }
    assert!(operator_nats("tls://owner.internal:4222", "relative.creds", None, &env).is_err());

    let error = operator_nats("", "/etc/trogon/operator.creds", None, &env)
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::MissingNatsServer));

    let error = operator_nats("tls://nats.internal:4222", "", None, &env)
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Authority));
    Ok(())
}

#[test]
fn operator_nats_requires_credentials_file_and_tls() -> Result<()> {
    let env = InMemoryEnv::new();
    let config = operator_nats(
        "tls://nats.internal:4222",
        "file:///etc/trogon/operator.creds",
        Some("file:///etc/trogon/nats-ca.pem"),
        &env,
    )?;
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
    .err()
    .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Authority));

    let env = InMemoryEnv::new();
    let error = operator_nats("tls://nats.internal:4222", "op://vault/item/field", None, &env)
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Authority));
    Ok(())
}

#[test]
fn missing_operator_nats_file_is_refused_without_connecting() -> Result<()> {
    let path = PathBuf::from("/tmp/trogon-missing-project-lifecycle-operator-nats.toml");
    let error = load_operator_nats(&path, &InMemoryEnv::new())
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Read(_)));
    Ok(())
}

#[test]
fn incomplete_operator_nats_file_is_refused() -> Result<()> {
    assert!(
        toml::from_str::<OperatorNatsWire>(r#"url = "tls://nats.internal:4222""#).is_err(),
        "creds field is required"
    );

    let wire: OperatorNatsWire = toml::from_str(
        r#"
url = "tls://nats.internal:4222"
creds = ""
"#,
    )?;
    let error = operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), &InMemoryEnv::new())
        .err()
        .context("expected invalid operator settings")?;
    assert!(matches!(error, OperatorNatsError::Authority));
    Ok(())
}
