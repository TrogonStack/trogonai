use super::*;
use crate::nats::subjects::CallerInboxPrefix;

#[test]
fn connection_inbox_prefix_accepts_replies_only_for_the_bound_caller() {
    let caller = SubjectPrincipal::from_tokens("person", "ana").unwrap();
    let foreign = SubjectPrincipal::from_tokens("person", "anastasia").unwrap();
    let prefix = CallerInboxPrefix::new(&caller).unwrap();
    let reply = format!("{prefix}.nuid.1");
    assert!(PrincipalReplyInbox::confined_to(&reply, &caller));
    assert!(!PrincipalReplyInbox::confined_to(&reply, &foreign));
}

#[test]
fn accepts_only_a_concrete_inbox_under_the_principal_prefix() {
    let caller = SubjectPrincipal::from_tokens("person", "ana").unwrap();
    let inbox = PrincipalReplyInbox::parse("_INBOX.person.ana.nuid.1").unwrap();
    assert_eq!(inbox.caller(), &caller);
    assert_eq!(inbox.as_str(), "_INBOX.person.ana.nuid.1");
    assert!(PrincipalReplyInbox::confined_to("_INBOX.person.ana.nuid.1", &caller));

    for subject in [
        "_INBOX.person.ana",
        "_INBOX.person.bea.nuid.1",
        "_INBOX.nuid.1",
        "_INBOX.>",
        "_INBOX.person.ana.>",
        "mcp.v1.client.desktop.person.ana.ping",
    ] {
        assert!(!PrincipalReplyInbox::confined_to(subject, &caller), "{subject}");
    }
}
