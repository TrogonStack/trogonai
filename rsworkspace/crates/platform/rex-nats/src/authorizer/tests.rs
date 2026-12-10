use super::*;
use crate::subjects::{BlockKey, SessionKey, SubjectTarget};

fn session_grant_authorizer(session: &SessionKey, method: AdapterMethod) -> DefaultAuthorizer {
    let caller = principal("agent", "build-agent");
    DefaultAuthorizer::new(GrantSet::new(vec![Grant::new(
        caller,
        method,
        SubjectTarget::Session(session.clone()),
    )]))
}

fn principal(kind: &str, id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_tokens(kind, id).expect("principal")
}

fn block_target(key: &str) -> SubjectTarget {
    SubjectTarget::Block(BlockKey::new(key).expect("block key"))
}

#[test]
fn default_denies_sensitive_methods_without_a_grant() {
    let authorizer = DefaultAuthorizer::default();
    let principal = principal("agent", "build-agent");
    for method in [
        AdapterMethod::SendInput,
        AdapterMethod::SendKeys,
        AdapterMethod::ReadScreen,
    ] {
        let target = block_target("018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3");
        let request = AuthorizationRequest {
            principal: &principal,
            method,
            target: &target,
        };
        assert_eq!(authorizer.decide(request), Decision::Deny, "{method}");
    }
}

#[test]
fn default_allows_non_sensitive_methods() {
    let authorizer = DefaultAuthorizer::default();
    let principal = principal("person", "alice");
    let target = SubjectTarget::Session(SessionKey::new("8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01").unwrap());
    for method in [
        AdapterMethod::ListSessions,
        AdapterMethod::OpenSession,
        AdapterMethod::RenameSession,
    ] {
        let request = AuthorizationRequest {
            principal: &principal,
            method,
            target: &target,
        };
        assert_eq!(authorizer.decide(request), Decision::Allow, "{method}");
    }
}

#[test]
fn explicit_grant_allows_only_the_matching_principal_method_and_target() {
    let caller = principal("agent", "build-agent");
    let target = block_target("018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3");
    let grant = Grant::new(caller.clone(), AdapterMethod::SendInput, target.clone());
    let authorizer = DefaultAuthorizer::new(GrantSet::new(vec![grant]));
    let request = AuthorizationRequest {
        principal: &caller,
        method: AdapterMethod::SendInput,
        target: &target,
    };
    assert_eq!(authorizer.decide(request), Decision::Allow);

    let other_target = block_target("118f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3");
    let request = AuthorizationRequest {
        principal: &caller,
        method: AdapterMethod::SendInput,
        target: &other_target,
    };
    assert_eq!(authorizer.decide(request), Decision::Deny);

    let other_principal = principal("agent", "other-agent");
    let request = AuthorizationRequest {
        principal: &other_principal,
        method: AdapterMethod::SendInput,
        target: &target,
    };
    assert_eq!(authorizer.decide(request), Decision::Deny);
}

#[test]
fn session_grant_allows_its_blocks_only_after_the_payload_session_is_known() {
    let caller = principal("agent", "build-agent");
    let session = SessionKey::new("8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01").expect("session");
    let other_session = SessionKey::new("9f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01").expect("session");
    let block = block_target("018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3");
    let authorizer = session_grant_authorizer(&session, AdapterMethod::SendInput);
    let request = AuthorizationRequest {
        principal: &caller,
        method: AdapterMethod::SendInput,
        target: &block,
    };

    assert_eq!(authorizer.decide(request), Decision::Deny);
    assert!(authorizer.defers_to_session(request));
    assert_eq!(authorizer.decide_with_session(request, &session), Decision::Allow);
    assert_eq!(authorizer.decide_with_session(request, &other_session), Decision::Deny);
}

#[test]
fn a_session_grant_does_not_cover_a_different_method_or_principal() {
    let session = SessionKey::new("8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01").expect("session");
    let block = block_target("018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3");
    let authorizer = session_grant_authorizer(&session, AdapterMethod::SendInput);

    let read_screen = AuthorizationRequest {
        principal: &principal("agent", "build-agent"),
        method: AdapterMethod::ReadScreen,
        target: &block,
    };
    assert_eq!(authorizer.decide_with_session(read_screen, &session), Decision::Deny);

    let other_principal = AuthorizationRequest {
        principal: &principal("agent", "other-agent"),
        method: AdapterMethod::SendInput,
        target: &block,
    };
    assert_eq!(
        authorizer.decide_with_session(other_principal, &session),
        Decision::Deny
    );
}

#[test]
fn deny_all_denies_every_method() {
    let authorizer = DenyAllAuthorizer;
    let principal = principal("person", "alice");
    let target = SubjectTarget::Host;
    for method in AdapterMethod::ALL {
        let request = AuthorizationRequest {
            principal: &principal,
            method,
            target: &target,
        };
        assert_eq!(authorizer.decide(request), Decision::Deny, "{method}");
    }
}
