use super::*;

fn prefix() -> AcpPrefix {
    AcpPrefix::new("checkout_reviewer").unwrap()
}

fn session() -> AcpSessionId {
    AcpSessionId::new("session-remy").unwrap()
}

#[test]
fn assigned_session_grants_name_one_session_and_prefix_commands() {
    let grants =
        AgentPermissions::for_assigned_session(&prefix(), &session(), "_INBOX.demo.acp.checkout_reviewer").unwrap();

    assert_eq!(grants.inbox_prefix(), "_INBOX.demo.acp.checkout_reviewer");
    assert!(
        grants
            .publish_allow()
            .contains(&"checkout_reviewer.v1.session.session-remy.agent.response".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"checkout_reviewer.v1.session.session-remy.client.session.update".to_owned())
    );
    assert!(grants.publish_allow().iter().all(|subject| {
        !subject.contains("session-other")
            && !subject.contains("checkout_lead")
            && !subject.starts_with("$KV.")
            && !subject.contains("STREAM.CREATE")
            && !subject.contains("STREAM.UPDATE")
            && subject != "_INBOX.>"
            && subject != ">"
    }));
    assert!(
        grants
            .publish_allow()
            .contains(&"$JS.API.STREAM.INFO.CHECKOUT_REVIEWER_COMMANDS".to_owned())
    );
    assert!(
        grants
            .publish_allow()
            .contains(&"$JS.API.CONSUMER.MSG.NEXT.CHECKOUT_REVIEWER_COMMANDS.AGENT_COMMANDS".to_owned())
    );
    assert!(
        grants
            .subscribe_allow()
            .contains(&"checkout_reviewer.v1.global.agent.>".to_owned())
    );
    assert!(
        grants
            .subscribe_allow()
            .contains(&"checkout_reviewer.v1.session.*.agent.ext.>".to_owned())
    );
    assert!(
        grants
            .subscribe_allow()
            .contains(&"_INBOX.demo.acp.checkout_reviewer.>".to_owned())
    );
    assert!(!grants.subscribe_allow().iter().any(|subject| subject == "_INBOX.>"));
}

#[test]
fn assigned_session_rejects_broad_or_malformed_inboxes() {
    for name in [
        "",
        "inbox.demo",
        "_INBOX",
        "_INBOX.>",
        "_INBOX.a.*",
        "_INBOX.a..b",
        "_INBOX.a b",
        "_INBOX.a.",
    ] {
        assert_eq!(
            AgentPermissions::for_assigned_session(&prefix(), &session(), name).unwrap_err(),
            AgentPermissionsError::InvalidInbox
        );
    }
}

#[test]
fn rejects_prefix_aliases_for_the_same_commands_stream() {
    for name in ["checkout.reviewer", "CHECKOUT_REVIEWER"] {
        let alias = AcpPrefix::new(name).unwrap();
        assert_eq!(
            AcpStream::Commands.stream_name(&alias),
            AcpStream::Commands.stream_name(&prefix())
        );
        assert_eq!(
            AgentPermissions::for_assigned_session(&alias, &session(), "_INBOX.demo.acp").unwrap_err(),
            AgentPermissionsError::InvalidPrefix
        );
    }
}
