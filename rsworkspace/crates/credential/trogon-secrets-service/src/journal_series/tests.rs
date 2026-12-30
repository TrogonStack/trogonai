use std::path::PathBuf;

use clap::Parser;
use clap::error::ErrorKind;
use nkeys::KeyPair;
use trogon_key_custody::journal_generation::JournalStore;

use super::*;
use crate::operator_nats::OperatorNatsError;
use crate::{ServiceArgs, ServiceCommand};

fn parse(args: &[&str]) -> ServiceArgs {
    ServiceArgs::try_parse_from(args).expect("command line parses")
}

fn initialize_command(args: ServiceArgs) -> JournalSeriesCommand {
    match args.command {
        Some(ServiceCommand::JournalSeries { command }) => command,
        other => panic!("expected journal-series command, got {other:?}"),
    }
}

fn tenant_key() -> String {
    KeyPair::new_account().public_key()
}

fn confirm_for(tenant: &str, store: JournalStore) -> String {
    format!("{tenant}.{}", store.as_str())
}

fn base_args<'a>(tenant: &'a str, store: &'a str, confirm: &'a str) -> Vec<&'a str> {
    vec![
        "trogon-secrets-service",
        "journal-series",
        "initialize",
        "--operator-nats-file",
        "/etc/trogon/operator-nats.toml",
        "--history-nats-file",
        "/etc/trogon/history-nats.toml",
        "--tenant",
        tenant,
        "--store",
        store,
        "--confirm-first-creation",
        confirm,
    ]
}

#[test]
fn initialize_parses_operator_history_tenant_store_and_confirmation() {
    let tenant = tenant_key();
    let store = JournalStore::PrimaryCompletions.as_str();
    let confirm = confirm_for(&tenant, JournalStore::PrimaryCompletions);
    let command = initialize_command(parse(&base_args(&tenant, store, &confirm)));

    assert_eq!(
        command,
        JournalSeriesCommand::Initialize {
            operator_nats_file: PathBuf::from("/etc/trogon/operator-nats.toml"),
            history_nats_file: PathBuf::from("/etc/trogon/history-nats.toml"),
            tenant: tenant.clone(),
            store: store.into(),
            confirm_first_creation: confirm,
        }
    );
}

#[test]
fn initialize_parses_sender_recoveries_store() {
    let tenant = tenant_key();
    let store = JournalStore::SenderRecoveries.as_str();
    let confirm = confirm_for(&tenant, JournalStore::SenderRecoveries);
    let command = initialize_command(parse(&base_args(&tenant, store, &confirm)));

    assert_eq!(
        command,
        JournalSeriesCommand::Initialize {
            operator_nats_file: PathBuf::from("/etc/trogon/operator-nats.toml"),
            history_nats_file: PathBuf::from("/etc/trogon/history-nats.toml"),
            tenant,
            store: store.into(),
            confirm_first_creation: confirm,
        }
    );
}

#[test]
fn initialize_requires_operator_history_tenant_store_and_confirmation() {
    let tenant = tenant_key();
    let store = JournalStore::PrimaryCompletions.as_str();
    let confirm = confirm_for(&tenant, JournalStore::PrimaryCompletions);

    let args = base_args(&tenant, store, &confirm);
    for option in (3..args.len()).step_by(2) {
        let mut missing = args.clone();
        missing.drain(option..option + 2);
        let error = ServiceArgs::try_parse_from(missing).expect_err("required option");
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument, "{}", args[option]);
    }
}

#[tokio::test]
async fn invalid_tenant_store_or_confirmation_fail_closed_before_config() {
    let path = PathBuf::from("/tmp/trogon-journal-series-should-not-be-read.toml");
    let args = ServiceArgs::try_parse_from(["trogon-secrets-service"]).expect("default args");
    let tenant = tenant_key();
    let store = JournalStore::PrimaryCompletions.as_str().to_owned();

    let command = JournalSeriesCommand::Initialize {
        operator_nats_file: path.clone(),
        history_nats_file: path.clone(),
        tenant: "not-an-account".into(),
        store: store.clone(),
        confirm_first_creation: confirm_for(&tenant, JournalStore::PrimaryCompletions),
    };
    let error = command.run(&args).await.expect_err("invalid tenant");
    assert!(matches!(error, JournalSeriesCommandError::Tenant));

    let command = JournalSeriesCommand::Initialize {
        operator_nats_file: path.clone(),
        history_nats_file: path.clone(),
        tenant: tenant.clone(),
        store: "SESSION_EVENTS".into(),
        confirm_first_creation: confirm_for(&tenant, JournalStore::PrimaryCompletions),
    };
    let error = command.run(&args).await.expect_err("session store is refused");
    assert!(matches!(error, JournalSeriesCommandError::Store));

    let command = JournalSeriesCommand::Initialize {
        operator_nats_file: path.clone(),
        history_nats_file: path.clone(),
        tenant: tenant.clone(),
        store: store.clone(),
        confirm_first_creation: "not-a-series".into(),
    };
    let error = command.run(&args).await.expect_err("confirmation is not a series");
    assert!(matches!(error, JournalSeriesCommandError::Confirmation));

    let sibling = confirm_for(&tenant, JournalStore::SenderRecoveries);
    let command = JournalSeriesCommand::Initialize {
        operator_nats_file: path.clone(),
        history_nats_file: path.clone(),
        tenant: tenant.clone(),
        store,
        confirm_first_creation: sibling,
    };
    let error = command.run(&args).await.expect_err("sibling store confirmation");
    assert!(matches!(error, JournalSeriesCommandError::Confirmation));

    let foreign = confirm_for(&tenant_key(), JournalStore::PrimaryCompletions);
    let command = JournalSeriesCommand::Initialize {
        operator_nats_file: path,
        history_nats_file: PathBuf::from("/tmp/trogon-journal-series-history-should-not-be-read.toml"),
        tenant,
        store: JournalStore::PrimaryCompletions.as_str().into(),
        confirm_first_creation: foreign,
    };
    let error = command.run(&args).await.expect_err("foreign series confirmation");
    assert!(matches!(error, JournalSeriesCommandError::Confirmation));
}

#[test]
fn operator_nats_errors_surface_without_connecting() {
    let error = JournalSeriesCommandError::from(OperatorNatsError::Authority);
    assert!(matches!(
        error,
        JournalSeriesCommandError::OperatorNats(OperatorNatsError::Authority)
    ));
}
