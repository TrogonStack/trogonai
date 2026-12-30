use std::time::Duration;

use nkeys::KeyPair;
use tokio_util::sync::CancellationToken;
use trogon_std::env::InMemoryEnv;

use super::{ensure_session_lease_entry_point, until_either_stops};
use crate::fixtures::service_settings::complete_env;
use crate::session_lease_section_wire::{SessionLeaseGrantWire, SessionLeaseSectionWire};
use crate::session_lease_startup::SessionLeaseStartup;
use crate::{SecretsServiceError, ServiceArgs, ServiceConfig};
use clap::Parser;
use trogon_std::fs::MemFs;

const STOPPED_WITHIN: Duration = Duration::from_secs(5);

/// A part that runs until it is told to stop.
async fn runs_until(stop: CancellationToken) -> Result<(), &'static str> {
    stop.cancelled().await;
    Ok(())
}

#[tokio::test]
async fn a_publisher_that_stops_on_its_own_stops_the_release_endpoint() {
    let shutdown = CancellationToken::new();

    let stopped = tokio::time::timeout(
        STOPPED_WITHIN,
        until_either_stops(&shutdown, runs_until, |_| async {
            Err::<(), _>("fake-publisher-stopped")
        }),
    )
    .await
    .expect("the release endpoint kept serving after the publisher stopped");

    assert_eq!(stopped, (Ok(()), Err("fake-publisher-stopped")));
    assert!(!shutdown.is_cancelled(), "a part stopping is not a shutdown");
}

#[tokio::test]
async fn a_release_endpoint_that_stops_on_its_own_stops_the_publisher() {
    let shutdown = CancellationToken::new();

    let stopped = tokio::time::timeout(
        STOPPED_WITHIN,
        until_either_stops(
            &shutdown,
            |_| async { Err::<(), _>("fake-endpoint-stopped") },
            runs_until,
        ),
    )
    .await
    .expect("the publisher kept publishing after the release endpoint stopped");

    assert_eq!(stopped, (Err("fake-endpoint-stopped"), Ok(())));
}

#[tokio::test]
async fn shutdown_stops_the_release_endpoint_and_the_publisher() {
    let shutdown = CancellationToken::new();
    shutdown.cancel();

    let stopped = tokio::time::timeout(STOPPED_WITHIN, until_either_stops(&shutdown, runs_until, runs_until))
        .await
        .expect("a part kept running after shutdown");

    assert_eq!(stopped, (Ok(()), Ok(())));
}

#[tokio::test]
async fn a_broker_that_stops_on_its_own_stops_the_session_lease_issuer() {
    let shutdown = CancellationToken::new();

    let stopped = tokio::time::timeout(
        STOPPED_WITHIN,
        until_either_stops(&shutdown, |_| async { Err::<(), _>("fake-broker-stopped") }, runs_until),
    )
    .await
    .expect("the session lease issuer kept serving after the broker stopped");

    assert_eq!(stopped, (Err("fake-broker-stopped"), Ok(())));
    assert!(!shutdown.is_cancelled(), "a sibling stopping is not a shutdown");
}

#[tokio::test]
async fn a_session_lease_issuer_that_stops_on_its_own_stops_the_broker() {
    let shutdown = CancellationToken::new();

    let stopped = tokio::time::timeout(
        STOPPED_WITHIN,
        until_either_stops(&shutdown, runs_until, |_| async { Err::<(), _>("fake-issuer-stopped") }),
    )
    .await
    .expect("the broker kept serving after the session lease issuer stopped");

    assert_eq!(stopped, (Ok(()), Err("fake-issuer-stopped")));
}

#[test]
fn ordinary_entry_points_refuse_an_enabled_session_issuer() {
    let env = complete_env();
    let config = ServiceConfig::resolve(
        &ServiceArgs::parse_from(["trogon-secrets-service"]),
        &env,
        &MemFs::new(),
    )
    .expect("base config");
    let account = KeyPair::new_account().public_key();
    let policy = |operation: &str| {
        SessionLeaseStartup::from_wire(
            SessionLeaseSectionWire {
                enabled: Some(true),
                tenant: Some(account.clone()),
                capacity: Some(1),
                boot_file: None,
                grants: vec![SessionLeaseGrantWire {
                    service: "session-writer".to_owned(),
                    operation: operation.to_owned(),
                }],
            },
            &InMemoryEnv::new(),
        )
        .expect("enabled session lease")
    };
    let session_lease = policy("seal");
    assert!(matches!(
        ensure_session_lease_entry_point(&config, session_lease.clone()),
        Err(SecretsServiceError::SessionLeasePolicyMismatch)
    ));
    let config = ServiceConfig {
        session_lease: session_lease.clone(),
        ..config
    };
    assert!(matches!(
        ensure_session_lease_entry_point(&config, SessionLeaseStartup::Disabled),
        Err(SecretsServiceError::SessionLeasePolicyMismatch)
    ));
    assert!(matches!(
        ensure_session_lease_entry_point(&config, policy("open")),
        Err(SecretsServiceError::SessionLeasePolicyMismatch)
    ));
    let mut configured = config.clone();
    configured.journal_lease_boot_file = Some("/etc/trogon/journal.toml".into());
    assert!(matches!(
        ensure_session_lease_entry_point(&configured, session_lease.clone()),
        Err(SecretsServiceError::JournalLeaseStartupRequired)
    ));
    ensure_session_lease_entry_point(&config, session_lease)
        .expect("combined broker and issuer entry point may serve the exact policy");
}
