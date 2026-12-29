use super::scoped_inbox;

#[test]
fn reply_requires_the_original_tenant_and_service_inbox() {
    let accepts = |subject| scoped_inbox(subject, "tenant-a", "writer");
    assert!(accepts("_INBOX.tenant-a.service.writer.session-lease.client.request"));
    for subject in [
        "_INBOX.other.service.writer.session-lease.client.request",
        "_INBOX.tenant-a.person.writer.session-lease.client.request",
        "_INBOX.tenant-a.service.writer2.session-lease.client.request",
        "_INBOX.tenant-a.service.writer",
        "_INBOX.tenant-a.service.writer.session-lease.",
        "_INBOX.tenant-a.service.writer.client.request",
        "_INBOX.tenant-a.service.writer.",
        "_INBOX.tenant-a.service.writer.*",
        "_INBOX.tenant-a.service.writer.session-lease.client.>",
        "_INBOX.tenant-a.service.writer.session-lease.client..request",
        "_INBOX.tenant-a.service.writer.client request",
        "_INBOX.tenant-a.service.writer.request\r\n",
        "tenant-a.sealing.v1.lease.service.writer.SESSION_EVENTS.seal",
        "$KV.SEALING_DATA_KEYS.tenant-a.SESSION_EVENTS",
    ] {
        assert!(!accepts(subject));
    }
}
