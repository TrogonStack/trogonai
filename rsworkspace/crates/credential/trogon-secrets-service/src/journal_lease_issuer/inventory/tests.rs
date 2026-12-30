use super::*;
use nkeys::KeyPair;

#[test]
fn grants_must_be_explicit_bounded_unique_and_scoped() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let store = JournalStore::PrimaryCompletions;
    let grant = |account: &TenantAccount, journal: JournalStore, operation: &str| {
        JournalLeaseScope::parse(&format!(
            "{account}.sealing.v1.lease.service.writer.{}.{operation}",
            journal.as_str()
        ))
        .unwrap()
    };
    let seal = grant(&tenant, store, "seal");
    let open = grant(&tenant, store, "open");
    let inventory = |scopes: Vec<JournalLeaseScope>| {
        JournalLeaseInventory::new(tenant.clone(), store, NonZeroUsize::new(2).unwrap(), scopes)
    };
    assert!(inventory(vec![seal.clone(), open.clone()]).is_ok());
    assert!(matches!(inventory(vec![]), Err(JournalLeaseInventoryError::Capacity)));
    assert!(matches!(
        inventory(vec![seal.clone(), seal.clone()]),
        Err(JournalLeaseInventoryError::Duplicate)
    ));
    assert!(matches!(
        inventory(vec![grant(&other, store, "open")]),
        Err(JournalLeaseInventoryError::Scope)
    ));
    assert!(matches!(
        inventory(vec![grant(&tenant, JournalStore::SenderRecoveries, "seal")]),
        Err(JournalLeaseInventoryError::Scope)
    ));
    assert!(matches!(
        JournalLeaseInventory::new(tenant.clone(), store, NonZeroUsize::MIN, [seal, open]),
        Err(JournalLeaseInventoryError::Capacity)
    ));
}
