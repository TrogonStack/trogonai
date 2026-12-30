use nkeys::{KeyPair, XKey};
use trogon_credential_domain::RuntimeServiceId;
use trogon_identity_types::SubjectPrincipal;
use trogon_secrets_client::{
    JournalLeaseClientConfig, JournalLeasePermission, JournalLeaseStore, RuntimeService, ServiceXkey, TenantAccount,
};

use super::{RegistryHandoffError, require_journal_lease_identities};

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn service(id: &str) -> SubjectPrincipal {
    RuntimeService::new(&RuntimeServiceId::new(id).unwrap())
        .unwrap()
        .principal()
        .clone()
}

fn lease(account: &TenantAccount, id: &str, store: JournalLeaseStore, key: &ServiceXkey) -> JournalLeaseClientConfig {
    JournalLeaseClientConfig::new(
        account.clone(),
        RuntimeService::new(&RuntimeServiceId::new(id).unwrap()).unwrap(),
        store,
        JournalLeasePermission::Writer,
        key.clone(),
    )
}

#[test]
fn journal_leases_must_match_outcome_writers_before_any_io() {
    let primary_key = ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap();
    let recovery_key = ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap();
    let account = tenant();
    let other = tenant();
    let sender_writer = service("sender-executor");
    let recipient_writer = service("recipient-executor");
    let sender = lease(
        &account,
        "sender-executor",
        JournalLeaseStore::PrimaryCompletions,
        &primary_key,
    );
    let recipient = lease(
        &account,
        "recipient-executor",
        JournalLeaseStore::PrimaryCompletions,
        &primary_key,
    );
    let recovery = lease(
        &account,
        "sender-executor",
        JournalLeaseStore::SenderRecoveries,
        &recovery_key,
    );

    assert!(
        require_journal_lease_identities(&sender, &sender_writer, &recipient, &recipient_writer, &recovery).is_ok()
    );

    let reused_key = lease(
        &account,
        "sender-executor",
        JournalLeaseStore::SenderRecoveries,
        &primary_key,
    );
    let other_key = lease(
        &account,
        "recipient-executor",
        JournalLeaseStore::PrimaryCompletions,
        &recovery_key,
    );
    for (right, reconnect) in [(&recipient, &reused_key), (&other_key, &recovery)] {
        assert!(matches!(
            require_journal_lease_identities(&sender, &sender_writer, right, &recipient_writer, reconnect),
            Err(RegistryHandoffError::Pins)
        ));
    }
    assert!(matches!(
        require_journal_lease_identities(&sender, &sender_writer, &sender, &sender_writer, &recovery),
        Err(RegistryHandoffError::Pins)
    ));

    assert!(matches!(
        require_journal_lease_identities(
            &lease(
                &account,
                "other-executor",
                JournalLeaseStore::PrimaryCompletions,
                &primary_key
            ),
            &sender_writer,
            &recipient,
            &recipient_writer,
            &recovery
        ),
        Err(RegistryHandoffError::Pins)
    ));
    assert!(matches!(
        require_journal_lease_identities(
            &sender,
            &sender_writer,
            &lease(
                &account,
                "wrong-recipient",
                JournalLeaseStore::PrimaryCompletions,
                &primary_key
            ),
            &recipient_writer,
            &recovery
        ),
        Err(RegistryHandoffError::Pins)
    ));
    assert!(matches!(
        require_journal_lease_identities(
            &sender,
            &sender_writer,
            &recipient,
            &recipient_writer,
            &lease(
                &account,
                "recipient-executor",
                JournalLeaseStore::SenderRecoveries,
                &recovery_key
            )
        ),
        Err(RegistryHandoffError::Pins)
    ));
    assert!(matches!(
        require_journal_lease_identities(
            &sender,
            &sender_writer,
            &recipient,
            &recipient_writer,
            &lease(
                &other,
                "sender-executor",
                JournalLeaseStore::SenderRecoveries,
                &recovery_key
            )
        ),
        Err(RegistryHandoffError::Pins)
    ));
    assert!(matches!(
        require_journal_lease_identities(
            &sender,
            &sender_writer,
            &lease(
                &other,
                "recipient-executor",
                JournalLeaseStore::PrimaryCompletions,
                &primary_key
            ),
            &recipient_writer,
            &recovery
        ),
        Err(RegistryHandoffError::Pins)
    ));
}
