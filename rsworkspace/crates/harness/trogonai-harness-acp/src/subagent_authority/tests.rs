use std::rc::Rc;

use super::*;
use crate::prompt::subagent_test_support::{CHILD, ROOT, prompt_handles_with_subagent_store};

#[test]
fn a_session_id_that_does_not_match_the_root_is_refused() {
    let cfg = Rc::new(crate::fixture::launch_config());
    let resolver = SubagentAuthority::new(cfg, crate::fixture::active_session());

    let outcome = resolver.resolve(&SessionId::new("other-session").expect("a valid session id"));

    assert_eq!(outcome, Err(HostResolveError::Unavailable));
}

#[test]
fn a_session_with_no_mcp_runtime_resolves_with_nothing_to_report() {
    let cfg = Rc::new(crate::fixture::launch_config());
    let session = crate::fixture::active_session();
    let root_id = session.session_id.clone();
    let resolver = SubagentAuthority::new(cfg, session);

    let authority = resolver.resolve(&root_id);

    assert!(authority.is_ok(), "a session with no MCP runtime still resolves");
}

#[test]
fn root_session_id_from_subagent_fixtures_resolves() {
    let handles = prompt_handles_with_subagent_store();
    let cfg = Rc::clone(&handles.cfg);
    let resolver = SubagentAuthority::new(cfg, handles.session.clone());
    let root_id = SessionId::new(ROOT).expect("a session id");

    assert!(resolver.resolve(&root_id).is_ok());
}

#[test]
fn resolved_authority_has_a_non_zero_generation() {
    let handles = prompt_handles_with_subagent_store();
    let cfg = Rc::clone(&handles.cfg);
    let resolver = SubagentAuthority::new(cfg, handles.session.clone());
    let root_id = SessionId::new(ROOT).expect("a session id");

    let authority = resolver.resolve(&root_id).expect("the root session resolves");
    assert!(authority.generation() > 0);
}

#[test]
fn resolved_authority_projects_permission_state_for_children() {
    let handles = prompt_handles_with_subagent_store();
    let cfg = Rc::clone(&handles.cfg);
    let resolver = SubagentAuthority::new(cfg, handles.session.clone());
    let root_id = SessionId::new(ROOT).expect("a session id");

    let authority = resolver.resolve(&root_id).expect("the root session resolves");
    let runtime_permissions = handles.session.runtime.borrow().permissions().clone();
    assert_eq!(
        authority.permission_state(),
        &runtime_permissions.project_for_child(&[])
    );
}

#[test]
fn child_session_id_is_refused() {
    let handles = prompt_handles_with_subagent_store();
    let cfg = Rc::clone(&handles.cfg);
    let resolver = SubagentAuthority::new(cfg, handles.session.clone());
    let child_id = SessionId::new(CHILD).expect("a session id");

    assert_eq!(resolver.resolve(&child_id), Err(HostResolveError::Unavailable));
}

#[test]
fn project_root_constant_resolves_for_subagent_fixtures() {
    let handles = prompt_handles_with_subagent_store();
    let cfg = Rc::clone(&handles.cfg);
    let resolver = SubagentAuthority::new(cfg, handles.session.clone());
    let root_id = SessionId::new(ROOT).expect("a session id");

    assert!(resolver.resolve(&root_id).is_ok());
}

#[test]
fn resolved_authority_generation_is_stable_across_repeated_resolves() {
    let handles = prompt_handles_with_subagent_store();
    let cfg = Rc::clone(&handles.cfg);
    let resolver = SubagentAuthority::new(cfg, handles.session.clone());
    let root_id = SessionId::new(ROOT).expect("a session id");
    let first = resolver.resolve(&root_id).expect("the root session resolves");
    let second = resolver.resolve(&root_id).expect("the root session resolves again");
    assert_eq!(first.generation(), second.generation());
}

#[test]
fn arbitrary_session_ids_that_are_not_the_root_are_refused() {
    let cfg = Rc::new(crate::fixture::launch_config());
    let resolver = SubagentAuthority::new(cfg, crate::fixture::active_session());
    let session_id = SessionId::new("00000000-0000-4000-8000-000000000099").expect("a valid session id");

    assert_eq!(resolver.resolve(&session_id), Err(HostResolveError::Unavailable));
}

#[test]
fn resolver_only_accepts_the_active_root_session_id() {
    let handles = prompt_handles_with_subagent_store();
    let cfg = Rc::clone(&handles.cfg);
    let resolver = SubagentAuthority::new(cfg, handles.session.clone());
    let root_id = handles.session.session_id.clone();
    let other = SessionId::new("00000000-0000-4000-8000-000000000010").expect("a valid session id");
    assert!(resolver.resolve(&root_id).is_ok());
    assert_eq!(resolver.resolve(&other), Err(HostResolveError::Unavailable));
}
