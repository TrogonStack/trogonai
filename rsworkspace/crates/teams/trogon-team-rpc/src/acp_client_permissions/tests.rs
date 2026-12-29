#![allow(clippy::unwrap_used)]

use super::*;

fn prefix() -> AcpPrefix {
    AcpPrefix::new("checkout_reviewer").unwrap()
}

fn session() -> AcpSessionId {
    AcpSessionId::new("session-remy").unwrap()
}

#[test]
fn assigned_session_grants_name_one_session_and_prefix_streams() {
    let grants =
        AcpClientPermissions::for_assigned_session(&prefix(), &session(), Some("_INBOX.demo.acp.checkout_reviewer"))
            .unwrap();

    assert!(
        grants
            .publish_allow()
            .contains(&"_INBOX.demo.acp.checkout_reviewer.>".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"checkout_reviewer.v1.session.session-remy.agent.prompt".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"checkout_reviewer.v1.session.session-remy.agent.cancel".to_owned())
    );
    assert!(grants.publish_allow().iter().all(|subject| {
        !subject.contains("session-other")
            && !subject.contains("checkout_lead")
            && !subject.starts_with("$KV.")
            && !subject.contains("STREAM.CREATE")
            && !subject.contains("STREAM.UPDATE")
            && !subject.contains("session-*.agent.prompt")
            && subject != "_INBOX.>"
            && subject != ">"
    }));
    assert!(
        !grants
            .publish_allow()
            .iter()
            .any(|subject| subject.contains(".agent.prompt") && subject.contains('*'))
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"$JS.API.CONSUMER.CREATE.CHECKOUT_REVIEWER_CLIENT_OPS".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"$JS.ACK.CHECKOUT_REVIEWER_RESPONSES.>".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"$JS.API.STREAM.INFO.CHECKOUT_REVIEWER_CLIENT_OPS".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"$JS.API.STREAM.INFO.CHECKOUT_REVIEWER_RESPONSES".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"$JS.API.CONSUMER.MSG.NEXT.CHECKOUT_REVIEWER_CLIENT_OPS.>".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"$JS.API.CONSUMER.MSG.NEXT.CHECKOUT_REVIEWER_RESPONSES.>".to_owned())
    );
    assert!(
        grants
            .subscribe_allow()
            .contains(&"checkout_reviewer.v1.session.*.client.>".to_owned())
    );
}

#[test]
fn omits_responder_inbox_publish_when_absent() {
    let grants = AcpClientPermissions::for_assigned_session(&prefix(), &session(), None).unwrap();
    assert!(
        !grants
            .publish_allow()
            .iter()
            .any(|subject| subject.starts_with("_INBOX."))
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"checkout_reviewer.v1.session.session-remy.agent.prompt".to_owned())
    );
}

#[test]
fn rejects_broad_or_malformed_inboxes() {
    for name in [
        "",
        "inbox.demo",
        "_INBOX",
        "_INBOX.>",
        "_INBOX.demo.>",
        "_INBOX.a.*",
        "_INBOX.a..b",
        "_INBOX.a b",
        "_INBOX.a.",
    ] {
        assert_eq!(
            AcpClientPermissions::for_assigned_session(&prefix(), &session(), Some(name)).unwrap_err(),
            AcpClientPermissionsError::InvalidInbox
        );
    }
}

#[test]
fn rejects_prefix_aliases_for_the_same_client_ops_stream() {
    for name in ["checkout.reviewer", "CHECKOUT_REVIEWER"] {
        let alias = AcpPrefix::new(name).unwrap();
        assert_eq!(
            AcpStream::ClientOps.stream_name(&alias),
            AcpStream::ClientOps.stream_name(&prefix())
        );
        assert_eq!(
            AcpClientPermissions::for_assigned_session(&alias, &session(), None).unwrap_err(),
            AcpClientPermissionsError::InvalidPrefix
        );
    }
}
