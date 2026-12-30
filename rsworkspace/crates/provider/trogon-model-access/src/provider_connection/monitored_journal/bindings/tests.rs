use super::*;
use nkeys::{KeyPair, XKey};
use trogon_credential_domain::RuntimeServiceId;
use trogon_secrets_client::{JournalLeasePermission, RuntimeService, ServiceXkey};

#[test]
fn writer_checks_the_deployment_tenant_store_and_operation_before_connecting() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let primary = JournalLeaseStore::PrimaryCompletions;
    let config = |permission| {
        JournalLeaseClientConfig::new(
            tenant.clone(),
            RuntimeService::new(&RuntimeServiceId::new("worker").unwrap()).unwrap(),
            primary,
            permission,
            ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap(),
        )
    };
    let writer = config(JournalLeasePermission::Writer);
    assert!(require_writer(&writer, &tenant, primary).is_ok());
    assert!(require_writer(&writer, &other, primary).is_err());
    assert!(require_writer(&writer, &tenant, JournalLeaseStore::SenderRecoveries).is_err());
    assert!(require_writer(&config(JournalLeasePermission::OpenOnly), &tenant, primary).is_err());
}
