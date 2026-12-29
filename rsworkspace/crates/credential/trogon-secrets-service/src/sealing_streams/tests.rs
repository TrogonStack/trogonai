use std::path::PathBuf;

use clap::Parser;
use clap::error::ErrorKind;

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
fn operator_nats_errors_map_to_sealing_stream_errors() {
    assert!(matches!(
        SealingStreamsProvisioningError::from(OperatorNatsError::Parse),
        SealingStreamsProvisioningError::Parse
    ));
    assert!(matches!(
        SealingStreamsProvisioningError::from(OperatorNatsError::MissingNatsServer),
        SealingStreamsProvisioningError::MissingNatsServer
    ));
    assert!(matches!(
        SealingStreamsProvisioningError::from(OperatorNatsError::Authority),
        SealingStreamsProvisioningError::Authority
    ));
}
