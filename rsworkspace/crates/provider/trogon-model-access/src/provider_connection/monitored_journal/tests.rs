mod tls_tests;

use nkeys::{KeyPair, XKey};
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_key_custody::journal_generation::JournalStore;
use trogon_nats::{Location, NatsAuth, NatsConfig};
use trogon_secrets_client::{
    JournalLeaseClientConfig, JournalLeasePermission, JournalLeaseStore, RuntimeService, ServiceXkey, TenantAccount,
};

use super::{MonitoredJournal, journal_store, series_from_config};

fn lease_config(store: JournalLeaseStore) -> JournalLeaseClientConfig {
    JournalLeaseClientConfig::new(
        TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        RuntimeService::new(&RuntimeServiceId::new("journal-worker").unwrap()).unwrap(),
        store,
        JournalLeasePermission::Writer,
        ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap(),
    )
}

fn authenticated_monitor() -> NatsConfig {
    NatsConfig::new(
        vec!["tls://127.0.0.1:1".to_owned()],
        NatsAuth::Credentials(Location::parse("/example/journal-monitor.creds").unwrap()),
    )
}

#[test]
fn maps_boot_selected_lease_store_onto_custody_journal_store() {
    assert_eq!(
        journal_store(JournalLeaseStore::PrimaryCompletions),
        JournalStore::PrimaryCompletions
    );
    assert_eq!(
        journal_store(JournalLeaseStore::SenderRecoveries),
        JournalStore::SenderRecoveries
    );
    assert_ne!(
        journal_store(JournalLeaseStore::PrimaryCompletions),
        JournalStore::SenderRecoveries
    );
}

#[test]
fn series_names_the_boot_pinned_journal_store() {
    let primary = lease_config(JournalLeaseStore::PrimaryCompletions);
    let sender = lease_config(JournalLeaseStore::SenderRecoveries);
    let primary_series = series_from_config(&primary).expect("primary series");
    let sender_series = series_from_config(&sender).expect("sender series");
    assert_eq!(
        primary_series.to_string(),
        format!(
            "{}.{}",
            primary.tenant(),
            JournalLeaseStore::PrimaryCompletions.as_str()
        )
    );
    assert_eq!(
        sender_series.to_string(),
        format!("{}.{}", sender.tenant(), JournalLeaseStore::SenderRecoveries.as_str())
    );
    assert_ne!(primary_series, sender_series);
    assert_eq!(
        primary.inbox_prefix().unwrap().as_str(),
        format!(
            "_INBOX.{}.{}.journal-primary-lease",
            primary.tenant(),
            primary.runtime_service()
        )
    );
    assert_eq!(
        sender.inbox_prefix().unwrap().as_str(),
        format!(
            "_INBOX.{}.{}.journal-sender-lease",
            sender.tenant(),
            sender.runtime_service()
        )
    );
}

#[tokio::test]
async fn cancelled_one_shot_never_confirms_delivery() {
    let monitor = authenticated_monitor();
    let lease = lease_config(JournalLeaseStore::PrimaryCompletions);
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    let outcome = MonitoredJournal::run_until_shutdown(&monitor, &monitor, lease, shutdown, |_| async {
        Ok("unexpected completion")
    })
    .await
    .expect("cancelled startup");
    assert!(outcome.is_none());
}

#[tokio::test]
async fn refuses_unauthenticated_monitor_before_callback() {
    let monitor = NatsConfig::new(vec!["tls://127.0.0.1:1".to_owned()], NatsAuth::None);
    let lease_nats = authenticated_monitor();
    let lease = lease_config(JournalLeaseStore::SenderRecoveries);
    let err = MonitoredJournal::run(&monitor, &lease_nats, lease, CancellationToken::new(), |_| async {
        Ok(())
    })
    .await
    .expect_err("unauthenticated monitor");
    assert!(matches!(err, super::MonitoredJournalError::MonitorUnauthenticated));
}

#[tokio::test]
async fn refuses_unauthenticated_lease_before_callback() {
    let monitor = authenticated_monitor();
    let lease_nats = NatsConfig::new(vec!["tls://127.0.0.1:1".to_owned()], NatsAuth::None);
    let lease = lease_config(JournalLeaseStore::PrimaryCompletions);
    let err = MonitoredJournal::run(&monitor, &lease_nats, lease, CancellationToken::new(), |_| async {
        Ok(())
    })
    .await
    .expect_err("unauthenticated lease");
    assert!(matches!(err, super::MonitoredJournalError::LeaseUnauthenticated));
}
