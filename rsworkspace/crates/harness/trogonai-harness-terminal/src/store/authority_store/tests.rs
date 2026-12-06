use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_types::SessionId;

use crate::attention::ActorRole;
use crate::authority::{
    AllowedControls, AuthorityGeneration, OwnerCatalogPrincipal, OwnerCatalogProof, Principal, TerminalLifetime,
    TransportRole,
};
use crate::shell::Backend;
use crate::text::{AbsolutePath, AuthorityText};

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

fn principal(session_id: &SessionId) -> Principal {
    Principal {
        profile_user: AuthorityText::new("alice").expect("well-formed text"),
        durable_session_id: session_id.clone(),
        workspace_root: AuthorityText::new("/work").expect("well-formed text"),
        cwd: AuthorityText::new("/work/dir").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    }
}

fn grant(session_id: &SessionId, actor: ActorRole) -> AuthorityGrant {
    AuthorityGrant::new(
        principal(session_id),
        actor,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("well-formed grant")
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
fn a_saved_authority_reads_back_the_same() {
    let mut capability = writable_capability();
    let session_id = id("r-session");
    let grant = grant(&session_id, ActorRole::Human);

    block_on(write_authority(&mut capability, &session_id, &grant, &proof(1), false))
        .expect("a well-formed authority saves");
    let loaded = block_on(load_authority(&mut capability, &session_id)).expect("it reads back");

    assert_eq!(grant, loaded.grant);
    assert!(!loaded.revoked);
}

#[test]
fn loading_an_authority_that_was_never_saved_is_not_found() {
    let mut capability = writable_capability();

    let error = block_on(load_authority(&mut capability, &id("nobody-here")))
        .expect_err("nothing was ever saved for this session");

    assert!(matches!(error, LoadAuthorityError::NotFound));
}

#[test]
fn loading_an_authority_written_for_a_different_session_is_invalid() {
    let mut capability = writable_capability();
    let session_id = id("r-session");
    let other_id = id("s-session");
    let grant = grant(&session_id, ActorRole::Human);

    block_on(write_authority(&mut capability, &session_id, &grant, &proof(1), false))
        .expect("a well-formed authority saves");
    let name = ManagedName::new(authority_name(&other_id)).expect("a well-formed name");
    let bytes = block_on(async {
        capability
            .open_file_read_only(
                ManagedChildKind::TerminalState,
                &ManagedName::new(authority_name(&session_id)).expect("a well-formed name"),
            )
            .await
            .expect("it was just written")
            .read_to_end(MAX_RECORD_BYTES)
            .await
            .expect("it reads back")
    });
    block_on(capability.atomic_replace(ManagedChildKind::TerminalState, &name, &bytes))
        .expect("a copy under the other session's name lands");

    let error = block_on(load_authority(&mut capability, &other_id)).expect_err("the stored session id does not match");

    assert!(matches!(error, LoadAuthorityError::Invalid(_)));
}

fn owner_catalog_principal(session_id: &SessionId) -> OwnerCatalogPrincipal {
    OwnerCatalogPrincipal {
        profile_user: AuthorityText::new("alice").expect("well-formed text"),
        durable_session_id: session_id.clone(),
        workspace_root: AbsolutePath::new("/work").expect("well-formed path"),
        transport_role: TransportRole::Interactive,
    }
}

fn owner_catalog_claim(session_id: &SessionId) -> OwnerCatalogAuthorityClaim {
    OwnerCatalogAuthorityClaim {
        principal: owner_catalog_principal(session_id),
        actor: ActorRole::Human,
        proof: owner_proof(1),
    }
}

#[test]
fn a_saved_owner_catalog_authority_reads_back_the_same() {
    let mut capability = writable_capability();
    let claim = owner_catalog_claim(&id("r-session"));

    block_on(write_owner_catalog_authority(&mut capability, "abc123", &claim)).expect("a well-formed authority saves");
    let loaded = block_on(load_owner_catalog_authority(&mut capability, "abc123")).expect("it reads back");

    assert_eq!(claim.principal, loaded.principal);
    assert_eq!(claim.actor, loaded.actor);
}

#[test]
fn loading_an_owner_catalog_authority_that_was_never_saved_is_not_found() {
    let mut capability = writable_capability();

    let error = block_on(load_owner_catalog_authority(&mut capability, "nobody-here"))
        .expect_err("nothing was ever saved under that name");

    assert!(matches!(error, LoadOwnerCatalogAuthorityError::NotFound));
}

#[test]
fn loading_a_schema_mismatched_owner_catalog_authority_is_invalid() {
    let mut capability = writable_capability();
    let mut wire = OwnerCatalogAuthorityWire {
        schema_version: OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION,
        principal: owner_catalog_principal(&id("r-session")),
        actor: ActorRole::Human,
        verifier: owner_catalog_verifier(&owner_catalog_claim(&id("r-session"))),
    };
    wire.schema_version += 1;
    let bytes = serde_json::to_vec(&wire).expect("it serializes");
    let name = ManagedName::new("abc123".to_owned()).expect("a well-formed name");
    block_on(capability.atomic_replace(ManagedChildKind::TerminalState, &name, &bytes))
        .expect("a hand-written entry lands");

    let error = block_on(load_owner_catalog_authority(&mut capability, "abc123"))
        .expect_err("a future schema version cannot be trusted");

    assert!(matches!(error, LoadOwnerCatalogAuthorityError::Invalid));
}
