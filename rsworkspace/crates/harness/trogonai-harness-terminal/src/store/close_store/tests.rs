use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_types::SessionId;

use crate::authority::AuthorityGeneration;
use crate::lifecycle::Lifecycle;
use crate::message::HostEvent;

use super::*;

fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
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

fn an_authority_revoked_event(id: u64) -> super::super::DurableEvent {
    super::super::DurableEvent {
        id,
        kind: HostEvent::AuthorityRevoked,
        lifecycle: Lifecycle::Running,
        cursor: crate::cursor::RawCursor::new(std::num::NonZeroU64::new(1).expect("nonzero"), 0),
        created_at_ms: 1,
    }
}

fn a_close_transaction() -> CloseTransaction {
    CloseTransaction {
        schema_version: super::super::CLOSE_TRANSACTION_SCHEMA_VERSION,
        updated_at_ms: 5,
        initiator_verifier: None,
        authority_generation: AuthorityGeneration::first(),
        authority_event: an_authority_revoked_event(1),
        lifecycle_event: None,
    }
}

#[test]
fn loading_a_close_transaction_that_was_never_written_is_none() {
    let mut capability = writable_capability();

    let loaded =
        block_on(load_close_transaction(&mut capability, &id("r-session"))).expect("no transaction is not an error");

    assert_eq!(None, loaded);
}

#[test]
fn deleting_a_close_transaction_that_was_never_written_still_succeeds() {
    let mut capability = writable_capability();

    block_on(delete_close_transaction(&mut capability, &id("r-session")))
        .expect("an absent transaction is not a failure to delete");
}

#[test]
fn a_written_close_transaction_reads_back_the_same() {
    let mut capability = writable_capability();
    let session_id = id("r-session");
    let transaction = a_close_transaction();

    block_on(write_close_transaction(&mut capability, &session_id, &transaction))
        .expect("a valid transaction writes down");
    let loaded = block_on(load_close_transaction(&mut capability, &session_id))
        .expect("it reads back")
        .expect("it is there");

    assert_eq!(transaction, loaded);

    block_on(delete_close_transaction(&mut capability, &session_id)).expect("it deletes");
    let after_delete =
        block_on(load_close_transaction(&mut capability, &session_id)).expect("no transaction is not an error");
    assert_eq!(None, after_delete);
}

#[test]
fn writing_a_transaction_that_fails_its_own_validation_is_refused() {
    let mut capability = writable_capability();
    let mut transaction = a_close_transaction();
    transaction.updated_at_ms = -1;

    let error = block_on(write_close_transaction(&mut capability, &id("r-session"), &transaction))
        .expect_err("a negative clock does not hang together");

    assert!(matches!(error, WriteCloseTransactionError::Invalid(_)));
}
