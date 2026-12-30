use super::*;
use crate::fixtures::{runtime_service, tenant};

#[test]
fn builds_the_caller_and_store_scoped_prefix() {
    let tenant = tenant();
    let service = runtime_service();
    let primary = journal_lease_inbox_prefix(&tenant, &service, JournalLeaseStore::PrimaryCompletions).unwrap();
    let sender = journal_lease_inbox_prefix(&tenant, &service, JournalLeaseStore::SenderRecoveries).unwrap();
    assert_eq!(
        primary.as_str(),
        format!("_INBOX.{tenant}.{service}.journal-primary-lease")
    );
    assert_eq!(
        sender.as_str(),
        format!("_INBOX.{tenant}.{service}.journal-sender-lease")
    );
    assert_ne!(primary.as_str(), sender.as_str());
    assert!(primary.as_str().len() <= 128);
    assert!(sender.as_str().len() <= 128);
}
