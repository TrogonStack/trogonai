use trogon_identity_types::{PrincipalId, PrincipalKind, SubjectPrincipal};
use trogon_nats::{DottedNatsToken, MAX_SUBJECT_TOKENS, validate_binding_version, validate_published_subject};

use super::*;
use crate::nats::subjects::{McpRole, PrincipalPeerSubject};
use crate::{McpPeerId, McpPrefix};

fn prefix() -> McpPrefix {
    McpPrefix::new("mcp").unwrap()
}

fn caller() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "ana").unwrap()
}

fn someone_else() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("person", "bob").unwrap()
}

fn peer(id: &str) -> McpPeerId {
    McpPeerId::new(id).unwrap()
}

fn route(role: McpRole, peer_id: &str, caller: &SubjectPrincipal, method: &str) -> PrincipalPeerSubject {
    PrincipalPeerSubject::for_method(&prefix(), role, &peer(peer_id), caller, method).unwrap()
}

fn matches(pattern: &str, subject: &str) -> bool {
    let mut subject_tokens = subject.split('.');
    for token in pattern.split('.') {
        match token {
            ">" => return subject_tokens.next().is_some(),
            "*" => {
                if subject_tokens.next().is_none() {
                    return false;
                }
            }
            literal => {
                if subject_tokens.next() != Some(literal) {
                    return false;
                }
            }
        }
    }
    subject_tokens.next().is_none()
}

#[test]
fn caller_grant_patterns_keep_the_principal_and_role_positions() {
    let prefix = McpPrefix::new("tenant.server.client.mcp").unwrap();
    let caller = caller();
    assert_eq!(
        CallerServerPublishSubject::new(&prefix, &caller).unwrap().to_string(),
        "tenant.server.client.mcp.v1.server.*.person.ana.>"
    );
    assert_eq!(
        CallerClientSubscribeSubject::new(&prefix, &caller).unwrap().to_string(),
        "tenant.server.client.mcp.v1.client.*.person.ana.>"
    );
    assert_eq!(
        CallerInboxSubscribeSubject::new(&caller).to_string(),
        "_INBOX.person.ana.>"
    );
    assert_eq!(
        CallerInboxPrefix::new(&caller).unwrap().to_string(),
        "_INBOX.person.ana"
    );
}

#[test]
fn a_caller_publishes_only_server_routes_that_name_it() {
    let publish = CallerServerPublishSubject::new(&prefix(), &caller()).unwrap();
    let own = route(McpRole::Server, "files", &caller(), "tools/call");
    let other_peer = route(McpRole::Server, "search", &caller(), "ping");
    let foreign = route(McpRole::Server, "files", &someone_else(), "tools/call");
    let client_direction = route(McpRole::Client, "desktop", &caller(), "sampling/createMessage");

    assert!(matches(publish.as_str(), &own.to_string()), "{own}");
    assert!(matches(publish.as_str(), &other_peer.to_string()), "{other_peer}");
    assert!(!matches(publish.as_str(), &foreign.to_string()), "{foreign}");
    assert!(
        !matches(publish.as_str(), &client_direction.to_string()),
        "{client_direction}"
    );
}

#[test]
fn a_caller_subscribes_only_to_client_routes_that_name_it() {
    let subscribe = CallerClientSubscribeSubject::new(&prefix(), &caller()).unwrap();
    let own = route(McpRole::Client, "desktop", &caller(), "sampling/createMessage");
    let foreign = route(McpRole::Client, "desktop", &someone_else(), "roots/list");
    let server_direction = route(McpRole::Server, "files", &caller(), "tools/list");

    assert!(matches(subscribe.as_str(), &own.to_string()), "{own}");
    assert!(!matches(subscribe.as_str(), &foreign.to_string()), "{foreign}");
    assert!(
        !matches(subscribe.as_str(), &server_direction.to_string()),
        "{server_direction}"
    );
}

#[test]
fn grant_patterns_require_exact_token_boundaries() {
    let publish = CallerServerPublishSubject::new(&prefix(), &caller()).unwrap();
    let subscribe = CallerClientSubscribeSubject::new(&prefix(), &caller()).unwrap();
    let inbox = CallerInboxSubscribeSubject::new(&caller());

    assert!(matches(publish.as_str(), "mcp.v1.server.files.person.ana.tools.call"));
    assert!(!matches(publish.as_str(), "mcp.v1.server.files.person.ana"));
    assert!(!matches(
        publish.as_str(),
        "mcp.v1.server.files.extra.person.ana.tools.call"
    ));
    assert!(!matches(
        publish.as_str(),
        "mcp.v1.server.files.person.anastasia.tools.call"
    ));
    assert!(matches(
        publish.as_str(),
        "mcp.v1.server.files.person.ana.tools.call.extra"
    ));

    assert!(matches(
        subscribe.as_str(),
        "mcp.v1.client.desktop.person.ana.sampling.create_message"
    ));
    assert!(!matches(
        subscribe.as_str(),
        "other.v1.client.desktop.person.ana.sampling.create_message"
    ));
    assert!(!matches(subscribe.as_str(), "mcp.v1.client.desktop.person.ana"));

    assert!(matches(inbox.as_str(), "_INBOX.person.ana.nuid"));
    assert!(!matches(inbox.as_str(), "_INBOX.person.ana"));
    assert!(!matches(inbox.as_str(), "_INBOX.person.anastasia.nuid"));
}

#[test]
fn a_caller_takes_replies_only_under_its_own_inbox_prefix() {
    let inbox = CallerInboxSubscribeSubject::new(&caller());
    let prefix = CallerInboxPrefix::new(&caller()).unwrap();

    assert_eq!(prefix.as_str(), "_INBOX.person.ana");
    assert_eq!(prefix.as_dotted_token().as_str(), prefix.as_str());
    assert_eq!(
        DottedNatsToken::new(prefix.as_str()).unwrap().as_str(),
        "_INBOX.person.ana"
    );
    assert!(matches(inbox.as_str(), "_INBOX.person.ana.nuid.1"));
    assert!(!matches(inbox.as_str(), "_INBOX.person.bob.nuid.1"));
    assert!(!matches(inbox.as_str(), "_INBOX.nuid.1"));
    assert!(!matches(inbox.as_str(), "_INBOX.>"));
    assert_ne!(inbox.as_str(), "_INBOX.>");
}

#[test]
fn hashed_principals_stay_one_token_in_every_grant_pattern() {
    let id = PrincipalId::new("indexer.example").unwrap();
    let caller = SubjectPrincipal::from_credential(PrincipalKind::Service, &id).unwrap();
    assert!(caller.id().is_hashed());

    let publish = CallerServerPublishSubject::new(&prefix(), &caller).unwrap();
    let subscribe = CallerClientSubscribeSubject::new(&prefix(), &caller).unwrap();
    let inbox = CallerInboxSubscribeSubject::new(&caller);
    let inbox_prefix = CallerInboxPrefix::new(&caller).unwrap();
    let token = caller.id().as_str();

    assert_eq!(publish.to_string(), format!("mcp.v1.server.*.service.{token}.>"));
    assert_eq!(subscribe.to_string(), format!("mcp.v1.client.*.service.{token}.>"));
    assert_eq!(inbox.to_string(), format!("_INBOX.service.{token}.>"));
    assert_eq!(inbox_prefix.to_string(), format!("_INBOX.service.{token}"));
    assert_eq!(publish.to_string().split('.').count(), 7);
    assert_eq!(inbox_prefix.to_string().split('.').count(), 3);

    let own =
        PrincipalPeerSubject::for_method(&prefix(), McpRole::Server, &peer("files"), &caller, "tools/list").unwrap();
    assert!(matches(publish.as_str(), &own.to_string()));
}

#[test]
fn malformed_prefixes_cannot_enter_a_grant() {
    for malformed in ["", "mcp.*", "mcp.>", "mcp prefix", "mcp..tenant"] {
        assert!(McpPrefix::new(malformed).is_err(), "{malformed}");
    }
}

#[test]
fn over_limit_prefixes_cannot_form_a_grant_pattern() {
    let caller = caller();
    let accepted = McpPrefix::new(["a"; MAX_SUBJECT_TOKENS - 6].join(".")).unwrap();
    let publish = CallerServerPublishSubject::new(&accepted, &caller).unwrap();
    let subscribe = CallerClientSubscribeSubject::new(&accepted, &caller).unwrap();
    assert_eq!(publish.to_string().split('.').count(), MAX_SUBJECT_TOKENS);
    assert_eq!(subscribe.to_string().split('.').count(), MAX_SUBJECT_TOKENS);

    let oversized = McpPrefix::new(["a"; MAX_SUBJECT_TOKENS - 5].join(".")).unwrap();
    assert!(CallerServerPublishSubject::new(&oversized, &caller).is_err());
    assert!(CallerClientSubscribeSubject::new(&oversized, &caller).is_err());
}

#[test]
fn constructed_mcp_grant_patterns_carry_the_binding_version() {
    let prefix = McpPrefix::new("tenant.mcp").unwrap();
    let publish = CallerServerPublishSubject::new(&prefix, &caller()).unwrap();
    let subscribe = CallerClientSubscribeSubject::new(&prefix, &caller()).unwrap();
    assert_eq!(validate_binding_version(publish.as_str(), prefix.as_str()), Ok(()));
    assert_eq!(validate_binding_version(subscribe.as_str(), prefix.as_str()), Ok(()));

    let concrete =
        PrincipalPeerSubject::for_method(&prefix, McpRole::Server, &peer("files"), &caller(), "ping").unwrap();
    assert_eq!(validate_published_subject(&concrete.to_string()), Ok(()));
    assert!(matches(publish.as_str(), &concrete.to_string()));
}
