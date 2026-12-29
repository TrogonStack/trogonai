use std::path::PathBuf;

use clap::Parser;
use clap::error::ErrorKind;
use trogon_nats::NatsAuth;
use trogon_std::env::InMemoryEnv;

use super::*;
use crate::{ServiceArgs, ServiceCommand};

fn parse(args: &[&str]) -> ServiceArgs {
    ServiceArgs::try_parse_from(args).expect("command line parses")
}

fn provision_command(args: ServiceArgs) -> SealingStreamsCommand {
    match args.command {
        Some(ServiceCommand::SealingStreams { command }) => command,
        other => panic!("expected sealing-streams command, got {other:?}"),
    }
}

#[test]
fn provision_parses_operator_nats_file_and_replicas() {
    let command = provision_command(parse(&[
        "trogon-secrets-service",
        "sealing-streams",
        "provision",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
        "--replicas",
        "5",
    ]));

    assert_eq!(
        command,
        SealingStreamsCommand::Provision {
            operator_nats_file: PathBuf::from("/etc/trogon/operator-nats.toml"),
            replicas: 5,
        }
    );
}

#[test]
fn provision_defaults_replicas_to_three() {
    let command = provision_command(parse(&[
        "trogon-secrets-service",
        "sealing-streams",
        "provision",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
    ]));

    assert_eq!(
        command,
        SealingStreamsCommand::Provision {
            operator_nats_file: PathBuf::from("/etc/trogon/operator-nats.toml"),
            replicas: 3,
        }
    );
}

#[test]
fn provision_refuses_missing_operator_nats_file() {
    let error = ServiceArgs::try_parse_from(["trogon-secrets-service", "sealing-streams", "provision"])
        .expect_err("operator NATS file is required");
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
}

#[test]
fn ambient_release_nats_env_is_not_used_as_operator_authority() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://ambient-release:4222");
    env.set("NATS_CREDS", "/etc/trogon/release.creds");
    env.set("NATS_CA", "/etc/trogon/release-ca.pem");

    let error = operator_nats("", "/etc/trogon/operator.creds", None, &env).unwrap_err();
    assert!(matches!(error, SealingStreamsProvisioningError::MissingNatsServer));

    let error = operator_nats("tls://nats.internal:4222", "", None, &env).unwrap_err();
    assert!(matches!(error, SealingStreamsProvisioningError::Authority));
}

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
    assert!(matches!(error, SealingStreamsProvisioningError::Authority));

    let env = InMemoryEnv::new();
    let error = operator_nats("tls://nats.internal:4222", "op://vault/item/field", None, &env).unwrap_err();
    assert!(matches!(error, SealingStreamsProvisioningError::Authority));
}

#[test]
fn missing_operator_nats_file_is_refused_without_connecting() {
    let path = PathBuf::from("/tmp/trogon-missing-operator-nats.toml");
    let error = load_operator_nats(&path, &InMemoryEnv::new()).unwrap_err();
    assert!(matches!(error, SealingStreamsProvisioningError::Read(_)));
}

#[test]
fn incomplete_operator_nats_file_is_refused() {
    assert!(
        toml::from_str::<super::OperatorNatsWire>(r#"url = "tls://nats.internal:4222""#).is_err(),
        "creds field is required"
    );

    let wire: super::OperatorNatsWire = toml::from_str(
        r#"
url = "tls://nats.internal:4222"
creds = ""
"#,
    )
    .expect("empty creds still parse");
    let error = operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), &InMemoryEnv::new()).unwrap_err();
    assert!(matches!(error, SealingStreamsProvisioningError::Authority));
}

#[tokio::test]
async fn sub_minimum_replicas_are_refused_before_reading_operator_nats() {
    let path = PathBuf::from("/tmp/trogon-sealing-streams-should-not-be-read.toml");
    for replicas in [0, 1, 2] {
        let command = SealingStreamsCommand::Provision {
            operator_nats_file: path.clone(),
            replicas,
        };
        let error = command.run().await.expect_err("replicas below three");
        assert!(
            matches!(error, SealingStreamsProvisioningError::Replicas),
            "replicas={replicas}: {error:?}"
        );
    }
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
    for endpoint in [
        "tls://user@localhost:4222",
        "tls://host:4222?token",
        "nats://host:4222",
    ] {
        assert!(operator_nats(endpoint, path, None, &env).is_err());
    }
    assert!(operator_nats("tls://operator.internal:4222", "relative.creds", None, &env).is_err());
}
