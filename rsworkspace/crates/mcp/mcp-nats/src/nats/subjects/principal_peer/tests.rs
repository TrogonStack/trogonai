use super::*;
use crate::nats::subjects::METHOD_TABLE;
use trogon_identity_types::{PrincipalId, PrincipalKind};
use trogon_nats::{MAX_SUBJECT_BYTES, MAX_SUBJECT_TOKENS};

#[test]
fn roles_in_prefix_peer_and_principal_do_not_move_the_caller_position() {
    let prefix = McpPrefix::new("tenant.server.client.mcp").unwrap();
    let peer = McpPeerId::new("client").unwrap();
    let caller = SubjectPrincipal::from_tokens("person", "server").unwrap();
    let subject = PrincipalPeerSubject::for_method(&prefix, McpRole::Server, &peer, &caller, "tools/call").unwrap();
    let wire = "tenant.server.client.mcp.v1.server.client.person.server.tools.call";
    assert_eq!(subject.to_string(), wire);
    let parsed = PrincipalPeerSubject::parse(&prefix, wire).unwrap();
    assert_eq!(parsed.role(), McpRole::Server);
    assert_eq!(parsed.peer_id(), &peer);
    assert_eq!(parsed.caller(), &caller);
    assert_eq!(parsed.method(), "tools/call");
    assert_eq!(parsed, subject);
}

#[test]
fn client_callbacks_keep_the_server_requests_principal() {
    let prefix = McpPrefix::new("mcp").unwrap();
    let request = PrincipalPeerSubject::parse(&prefix, "mcp.v1.server.files.agent.worker.tools.list").unwrap();
    let client = McpPeerId::new("desktop").unwrap();
    let callback = PrincipalPeerSubject::for_method(
        &prefix,
        McpRole::Client,
        &client,
        request.caller(),
        "sampling/createMessage",
    )
    .unwrap();
    assert_eq!(
        callback.to_string(),
        "mcp.v1.client.desktop.agent.worker.sampling.create_message"
    );
    assert_eq!(
        PrincipalPeerSubject::parse(&prefix, &callback.to_string()).unwrap(),
        callback
    );
}

#[test]
fn known_and_escaped_methods_round_trip() {
    let prefix = McpPrefix::new("mcp").unwrap();
    let peer = McpPeerId::new("peer").unwrap();
    let id = PrincipalId::new("indexer.example").unwrap();
    let caller = SubjectPrincipal::from_credential(PrincipalKind::Service, &id).unwrap();
    for role in [McpRole::Server, McpRole::Client] {
        for method in METHOD_TABLE
            .iter()
            .map(|(name, _)| *name)
            .chain(["vendor/東京.*.>", ""])
        {
            let subject = PrincipalPeerSubject::for_method(&prefix, role, &peer, &caller, method).unwrap();
            assert_eq!(
                PrincipalPeerSubject::parse(&prefix, &subject.to_string()).unwrap(),
                subject
            );
        }
    }
}

#[test]
fn malformed_legacy_and_foreign_routes_cannot_supply_a_caller() {
    let prefix = McpPrefix::new("mcp").unwrap();
    for wire in [
        "mcp2.v1.server.files.person.ana.tools.list",
        "mcp.foreign.v1.server.files.person.ana.tools.list",
        "mcp.v2.server.files.person.ana.tools.list",
        "mcp.v1.other.files.person.ana.tools.list",
        "mcp.v1.server.files.tools.list",
        "mcp.v1.client.desktop.sampling.create_message",
        "mcp.v1.server.*.person.ana.tools.list",
        "mcp.v1.server.files.unknown.ana.tools.list",
        "mcp.v1.server.files.person.~bad.tools.list",
        "mcp.v1.server.files.person..tools.list",
        "mcp.v1.server.files.person.ana",
        "mcp.v1.server.files.person.ana.server.files.person.bob.tools.list",
        "mcp.v1.server.files.person.ana.custom.invalid!",
        "mcp.v1.server.files.person.ana.custom.dG9vbHMvbGlzdA",
    ] {
        assert!(PrincipalPeerSubject::parse(&prefix, wire).is_err(), "{wire}");
    }
}

#[test]
fn subject_budget_includes_the_principal_and_every_method_token() {
    let caller = SubjectPrincipal::from_tokens("agent", "worker").unwrap();
    let peer = McpPeerId::new("p".repeat(128)).unwrap();
    let tail = format!(".v1.server.{peer}.{caller}.tools.list");
    for (boundary, extra) in [
        ("a".repeat(MAX_SUBJECT_BYTES - tail.len()), "a"),
        (["a"; MAX_SUBJECT_TOKENS - 7].join("."), ".a"),
    ] {
        let prefix = McpPrefix::new(&boundary).unwrap();
        let accepted =
            PrincipalPeerSubject::for_method(&prefix, McpRole::Server, &peer, &caller, "tools/list").unwrap();
        assert_eq!(
            PrincipalPeerSubject::parse(&prefix, &accepted.to_string()).unwrap(),
            accepted
        );

        let oversized = McpPrefix::new(format!("{boundary}{extra}")).unwrap();
        assert!(PrincipalPeerSubject::for_method(&oversized, McpRole::Server, &peer, &caller, "tools/list").is_err());
        assert!(PrincipalPeerSubject::parse(&oversized, &format!("{oversized}{tail}")).is_err());
    }
}
