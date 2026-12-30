use trogon_key_custody::journal_generation::JournalStore;

use super::scoped_inbox;

#[test]
fn reply_requires_the_original_tenant_service_and_store_inbox() {
    let primary = |subject| scoped_inbox(subject, "tenant-a", "writer", JournalStore::PrimaryCompletions);
    let sender = |subject| scoped_inbox(subject, "tenant-a", "writer", JournalStore::SenderRecoveries);

    assert!(primary(
        "_INBOX.tenant-a.service.writer.journal-primary-lease.client.request"
    ));
    assert!(sender(
        "_INBOX.tenant-a.service.writer.journal-sender-lease.client.request"
    ));

    // Sibling journal inbox is never admitted for the bound store.
    assert!(!primary(
        "_INBOX.tenant-a.service.writer.journal-sender-lease.client.request"
    ));
    assert!(!sender(
        "_INBOX.tenant-a.service.writer.journal-primary-lease.client.request"
    ));

    for subject in [
        "_INBOX.other.service.writer.journal-primary-lease.client.request",
        "_INBOX.tenant-a.person.writer.journal-primary-lease.client.request",
        "_INBOX.tenant-a.service.writer2.journal-primary-lease.client.request",
        "_INBOX.tenant-a.service.writer",
        "_INBOX.tenant-a.service.writer.journal-primary-lease.",
        "_INBOX.tenant-a.service.writer.client.request",
        "_INBOX.tenant-a.service.writer.",
        "_INBOX.tenant-a.service.writer.*",
        "_INBOX.tenant-a.service.writer.journal-primary-lease.client.>",
        "_INBOX.tenant-a.service.writer.journal-primary-lease.client..request",
        "_INBOX.tenant-a.service.writer.client request",
        "_INBOX.tenant-a.service.writer.request\r\n",
        "_INBOX.tenant-a.service.writer.session-lease.client.request",
        "tenant-a.sealing.v1.lease.service.writer.PROVIDER_PRIMARY_COMPLETIONS.seal",
        "tenant-a.sealing.v1.lease.service.writer.SESSION_EVENTS.seal",
        "$KV.SEALING_DATA_KEYS.tenant-a.PROVIDER_PRIMARY_COMPLETIONS",
    ] {
        assert!(!primary(subject), "{subject}");
        assert!(!sender(subject), "{subject}");
    }
}
