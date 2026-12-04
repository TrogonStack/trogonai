use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;

use super::super::naming::{monitors_name, proof_name, record_name};
use super::*;

fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

fn name(text: String) -> ManagedName {
    ManagedName::new(text).expect("a well-formed name")
}

fn writable_capability() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .expect("a private directory is one trogonai will keep state in")
}

#[test]
fn distinct_recognizable_names_collect_their_own_session_ids() {
    let a = id("session-a");
    let b = id("session-b");
    let names = [name(record_name(&a)), name(monitors_name(&b))];

    assert_eq!(vec![a, b], collect_artifact_ids(&names));
}

#[test]
fn an_unrecognized_name_contributes_nothing() {
    let names = [name("not-a-known-shape.json".to_owned())];

    assert_eq!(Vec::<SessionId>::new(), collect_artifact_ids(&names));
}

#[test]
fn the_same_session_id_named_twice_is_collected_once_in_first_seen_order() {
    let a = id("session-a");
    let b = id("session-b");
    let names = [name(record_name(&a)), name(monitors_name(&b)), name(proof_name(&a))];

    assert_eq!(vec![a, b], collect_artifact_ids(&names));
}

#[test]
fn cleanup_deletes_only_the_named_sessions_artifacts_from_both_branches() {
    let mut state = writable_capability();
    let mut proofs = writable_capability();
    let target = id("r-session");
    let other = id("s-session");
    block_on(state.atomic_replace(ManagedChildKind::TerminalState, &name(record_name(&target)), b"{}"))
        .expect("a write lands");
    block_on(state.atomic_replace(ManagedChildKind::TerminalState, &name(record_name(&other)), b"{}"))
        .expect("a write lands");
    block_on(proofs.atomic_replace(ManagedChildKind::TerminalProofs, &name(proof_name(&target)), &[0; 32]))
        .expect("a write lands");

    block_on(cleanup_session_artifacts(&mut state, Some(&mut proofs), &target));

    let remaining_state = block_on(state.iterate(ManagedChildKind::TerminalState)).expect("the branch still lists");
    assert_eq!(
        vec![name(record_name(&other))],
        remaining_state,
        "only the other session's record survives"
    );
    let remaining_proofs = block_on(proofs.iterate(ManagedChildKind::TerminalProofs)).expect("the branch still lists");
    assert!(remaining_proofs.is_empty());
}

#[test]
fn cleanup_without_a_proofs_capability_only_touches_state() {
    let mut state = writable_capability();
    let target = id("r-session");
    block_on(state.atomic_replace(ManagedChildKind::TerminalState, &name(record_name(&target)), b"{}"))
        .expect("a write lands");

    block_on(cleanup_session_artifacts(&mut state, None, &target));

    let remaining = block_on(state.iterate(ManagedChildKind::TerminalState)).expect("the branch still lists");
    assert!(remaining.is_empty());
}

#[test]
fn cleanup_of_an_empty_branch_does_nothing() {
    let mut state = writable_capability();

    block_on(cleanup_session_artifacts(&mut state, None, &id("r-session")));
}
