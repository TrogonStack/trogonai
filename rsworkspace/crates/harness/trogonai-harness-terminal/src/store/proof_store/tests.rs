use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_types::SessionId;

use super::*;

fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

fn proof(byte: u8) -> HolderProof {
    HolderProof::new([byte; 32]).expect("non-empty proof")
}

fn owner_proof(byte: u8) -> OwnerCatalogProof {
    OwnerCatalogProof::new([byte; 32]).expect("non-empty proof")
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
fn a_saved_proof_reads_back_the_same() {
    let mut capability = writable_capability();
    let session_id = id("r-session");
    let proof = proof(7);

    block_on(write_proof(&mut capability, &session_id, &proof)).expect("a proof writes down");
    let loaded = block_on(read_proof(&mut capability, &session_id)).expect("it reads back");

    assert_eq!(proof, loaded);
}

#[test]
fn reading_a_proof_that_was_never_written_is_not_found() {
    let mut capability = writable_capability();

    let error = block_on(read_proof(&mut capability, &id("nobody-here")))
        .expect_err("nothing was ever written for this session");

    assert!(matches!(error, ReadProofError::NotFound));
}

#[test]
fn a_proof_of_the_wrong_length_is_invalid() {
    let mut capability = writable_capability();
    let session_id = id("r-session");
    let name = ManagedName::new(proof_name(&session_id)).expect("a well-formed name");
    block_on(capability.atomic_replace(ManagedChildKind::TerminalProofs, &name, &[1; 10]))
        .expect("a short write still lands");

    let error = block_on(read_proof(&mut capability, &session_id)).expect_err("ten bytes is not a proof");

    assert!(matches!(error, ReadProofError::Invalid));
}

#[test]
fn a_saved_owner_catalog_proof_reads_back_the_same() {
    let mut capability = writable_capability();
    let proof = owner_proof(3);

    block_on(write_owner_catalog_proof(&mut capability, "abc123", &proof)).expect("a proof writes down");
    let loaded = block_on(read_owner_catalog_proof(&mut capability, "abc123")).expect("it reads back");

    assert_eq!(proof, loaded);
}

#[test]
fn reading_an_owner_catalog_proof_that_was_never_written_is_not_found() {
    let mut capability = writable_capability();

    let error = block_on(read_owner_catalog_proof(&mut capability, "nobody-here"))
        .expect_err("nothing was ever written under that name");

    assert!(matches!(error, ReadProofError::NotFound));
}
