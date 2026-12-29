use std::path::PathBuf;

use clap::Parser;
use clap::error::ErrorKind;
use nkeys::KeyPair;

use super::*;
use crate::operator_nats::OperatorNatsError;
use crate::{ServiceArgs, ServiceCommand};

fn parse(args: &[&str]) -> ServiceArgs {
    ServiceArgs::try_parse_from(args).expect("command line parses")
}

fn initialize_command(args: ServiceArgs) -> SessionSeriesCommand {
    match args.command {
        Some(ServiceCommand::SessionSeries { command }) => command,
        other => panic!("expected session-series command, got {other:?}"),
    }
}

fn tenant_key() -> String {
    KeyPair::new_account().public_key()
}

fn confirm_for(tenant: &str) -> String {
    format!("{tenant}.{SESSION_EVENTS_STORE}")
}

fn base_args<'a>(tenant: &'a str, confirm: &'a str) -> Vec<&'a str> {
    vec![
        "trogon-secrets-service",
        "session-series",
        "initialize",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
        "--tenant",
        tenant,
        "--session-namespace",
        "sessions",
        "--confirm-first-creation",
        confirm,
    ]
}

#[test]
fn initialize_parses_operator_tenant_namespace_replicas_and_confirmation() {
    let tenant = tenant_key();
    let confirm = confirm_for(&tenant);
    let mut args = base_args(&tenant, &confirm);
    args.extend(["--minimum-replicas", "5"]);
    let command = initialize_command(parse(&args));

    assert_eq!(
        command,
        SessionSeriesCommand::Initialize {
            operator_nats_file: PathBuf::from("/etc/trogon/operator-nats.toml"),
            tenant: tenant.clone(),
            session_namespace: "sessions".into(),
            minimum_replicas: 5,
            confirm_first_creation: confirm,
        }
    );
}

#[test]
fn initialize_defaults_minimum_replicas_to_three() {
    let tenant = tenant_key();
    let confirm = confirm_for(&tenant);
    let command = initialize_command(parse(&base_args(&tenant, &confirm)));
    assert_eq!(
        command,
        SessionSeriesCommand::Initialize {
            operator_nats_file: PathBuf::from("/etc/trogon/operator-nats.toml"),
            tenant,
            session_namespace: "sessions".into(),
            minimum_replicas: 3,
            confirm_first_creation: confirm,
        }
    );
}

#[test]
fn initialize_requires_operator_nats_tenant_namespace_and_confirmation() {
    let tenant = tenant_key();
    let confirm = confirm_for(&tenant);
    let error = ServiceArgs::try_parse_from([
        "trogon-secrets-service",
        "session-series",
        "initialize",
        "--tenant",
        &tenant,
        "--session-namespace",
        "sessions",
        "--confirm-first-creation",
        &confirm,
    ])
    .expect_err("operator NATS file is required");
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);

    let error = ServiceArgs::try_parse_from([
        "trogon-secrets-service",
        "session-series",
        "initialize",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
        "--session-namespace",
        "sessions",
        "--confirm-first-creation",
        &confirm,
    ])
    .expect_err("tenant is required");
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);

    let error = ServiceArgs::try_parse_from([
        "trogon-secrets-service",
        "session-series",
        "initialize",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
        "--tenant",
        &tenant,
        "--confirm-first-creation",
        &confirm,
    ])
    .expect_err("session namespace is required");
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);

    let error = ServiceArgs::try_parse_from([
        "trogon-secrets-service",
        "session-series",
        "initialize",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
        "--tenant",
        &tenant,
        "--session-namespace",
        "sessions",
    ])
    .expect_err("series confirmation is required");
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
}

#[tokio::test]
async fn invalid_replicas_tenant_or_confirmation_fail_closed_before_config() {
    let path = PathBuf::from("/tmp/trogon-session-series-should-not-be-read.toml");
    let args = ServiceArgs::try_parse_from(["trogon-secrets-service"]).expect("default args");
    let tenant = tenant_key();

    let command = SessionSeriesCommand::Initialize {
        operator_nats_file: path.clone(),
        tenant: "not-an-account".into(),
        session_namespace: "sessions".into(),
        minimum_replicas: 3,
        confirm_first_creation: confirm_for(&tenant),
    };
    let error = command.run(&args).await.expect_err("invalid tenant");
    assert!(matches!(error, SessionSeriesCommandError::Tenant));

    let command = SessionSeriesCommand::Initialize {
        operator_nats_file: path.clone(),
        tenant: tenant.clone(),
        session_namespace: "sessions".into(),
        minimum_replicas: 0,
        confirm_first_creation: confirm_for(&tenant),
    };
    let error = command.run(&args).await.expect_err("replicas below one");
    assert!(matches!(error, SessionSeriesCommandError::Replicas));

    let command = SessionSeriesCommand::Initialize {
        operator_nats_file: path.clone(),
        tenant: tenant.clone(),
        session_namespace: "sessions".into(),
        minimum_replicas: 6,
        confirm_first_creation: confirm_for(&tenant),
    };
    let error = command.run(&args).await.expect_err("replicas above five");
    assert!(matches!(error, SessionSeriesCommandError::Replicas));

    let command = SessionSeriesCommand::Initialize {
        operator_nats_file: path.clone(),
        tenant: tenant.clone(),
        session_namespace: "sessions".into(),
        minimum_replicas: 3,
        confirm_first_creation: "sessions".into(),
    };
    let error = command.run(&args).await.expect_err("namespace is not a series");
    assert!(matches!(error, SessionSeriesCommandError::Confirmation));

    let foreign = confirm_for(&tenant_key());
    let command = SessionSeriesCommand::Initialize {
        operator_nats_file: path,
        tenant,
        session_namespace: "sessions".into(),
        minimum_replicas: 3,
        confirm_first_creation: foreign,
    };
    let error = command.run(&args).await.expect_err("foreign series confirmation");
    assert!(matches!(error, SessionSeriesCommandError::Confirmation));
}

#[test]
fn namespace_is_never_accepted_as_tenant_identity() {
    let namespace = "sessions";
    assert!(
        TenantAccount::parse(namespace).is_err(),
        "Session namespace tokens are not account tenants"
    );
    let tenant = TenantAccount::parse(&tenant_key()).expect("account tenant");
    assert_ne!(tenant.as_str(), namespace);
    assert!(
        namespace.parse::<SeriesId>().is_err(),
        "Session namespace is not a sealing series"
    );
}

#[test]
fn operator_nats_errors_surface_without_connecting() {
    let error = SessionSeriesCommandError::from(OperatorNatsError::Authority);
    assert!(matches!(
        error,
        SessionSeriesCommandError::OperatorNats(OperatorNatsError::Authority)
    ));
}
