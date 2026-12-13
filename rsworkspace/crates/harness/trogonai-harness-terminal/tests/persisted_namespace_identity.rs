//! Wire and storage identities are pinned: any change to them is deliberate.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, OperatingSystem, PrivateDirHandle};
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, Mode, SessionChildCapability};
use trogonai_harness_terminal::attention::ActorRole;
use trogonai_harness_terminal::authority::{OwnerCatalogPrincipal, TransportRole};
use trogonai_harness_terminal::checkpoint::CheckpointChecksum;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_terminal::frame::FrameHeader;
use trogonai_harness_terminal::host::resolve_profile_endpoint_selection;
use trogonai_harness_terminal::store::{
    OwnerCatalogAuthorityReload, OwnerCatalogAuthorityWire, load_or_create_owner_catalog_claim,
};
use trogonai_harness_terminal::text::{AbsolutePath, AuthorityText};
use trogonai_harness_types::{Profile, SessionId};

#[test]
fn established_headers_decode_and_render_without_drifting_from_the_pinned_protocol_identity() {
    for revision in [4, 5] {
        let wire = [
            b'T', b'G', b'T', b'H', revision, 0, 2, 5, 4, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0,
        ];
        let header = FrameHeader::decode(&wire).expect("a pinned terminal frame header");
        assert_eq!(header.revision(), u16::from(revision));
        assert_eq!(header.render(), wire);
    }
}

#[test]
fn a_header_with_a_foreign_magic_is_refused_by_name() {
    let mut wire = [0u8; 28];
    wire[..4].copy_from_slice(b"ZZZZ");
    wire[4] = 5;
    assert!(matches!(
        FrameHeader::decode(&wire),
        Err(trogonai_harness_terminal::frame::InvalidFrameHeaderError::InvalidFrameMagic)
    ));
}

#[test]
fn an_engine_checkpoint_with_a_foreign_magic_is_refused_not_misparsed() {
    let mut payload = Grid::new(3, 2).unwrap().checkpoint_payload().unwrap();
    payload[..4].copy_from_slice(b"ZZZZ");
    assert!(Grid::restore_checkpoint(&payload).is_err());
}

#[test]
fn engine_checkpoints_carry_the_pinned_payload_identity() {
    let payload = Grid::new(3, 2).unwrap().checkpoint_payload().unwrap();
    assert_eq!(&payload[..4], b"TGTE");
    let restored = Grid::restore_checkpoint(&payload).expect("a pinned engine checkpoint");
    assert_eq!(restored.checkpoint_payload().unwrap(), payload);
}

#[test]
fn fallback_profile_hashes_use_the_pinned_domains() {
    let root = PathBuf::from("/profiles").join("a".repeat(120)).join("chosen");
    for (os, runtime) in [
        (OperatingSystem::MacOs, "/private/tmp"),
        (OperatingSystem::Linux, "/tmp"),
    ] {
        for (profile, digest) in [
            (Profile::in_home(&root), "59f17203d31920b6d308466b86294394"),
            (Profile::at(root.clone()), "3182bcd500521fa185c6722623af8d22"),
        ] {
            let selection = resolve_profile_endpoint_selection(os, &profile, 7).unwrap();
            assert!(selection.uses_fallback);
            assert_eq!(
                selection.endpoint_path,
                PathBuf::from(runtime)
                    .join(format!("trogonai-terminal-7-{digest}"))
                    .join("host.sock")
            );
        }
    }
}

#[test]
fn pinned_owner_catalog_key_and_verifier_reload_without_minting_a_new_proof() {
    let root = MemoryPrivateDir::new();
    let mut owner = block_on(SessionChildCapability::init(
        root as Arc<dyn PrivateDirHandle>,
        "/profiles/example/sessions/sess-1",
        Mode::Writable,
    ))
    .unwrap();
    let principal = OwnerCatalogPrincipal {
        profile_user: AuthorityText::new("alice").unwrap(),
        durable_session_id: SessionId::new("sess-1").unwrap(),
        workspace_root: AbsolutePath::new("/work").unwrap(),
        transport_role: TransportRole::Interactive,
    };
    let wire = OwnerCatalogAuthorityWire {
        schema_version: 2,
        principal: principal.clone(),
        actor: ActorRole::Human,
        verifier: CheckpointChecksum::from_bytes([
            30, 135, 83, 24, 18, 56, 5, 117, 179, 52, 245, 243, 207, 214, 134, 205, 155, 48, 204, 55, 7, 29, 160, 12,
            110, 68, 2, 50, 155, 254, 12, 124,
        ]),
    };
    let key = "f95e67854e6859f130d2eb86563b88485bfe703fcbad069ae52563bf788d00eb";
    block_on(owner.atomic_replace(
        ManagedChildKind::TerminalState,
        &ManagedName::new(format!("catalog-authority-{key}.json")).unwrap(),
        &serde_json::to_vec(&wire).unwrap(),
    ))
    .unwrap();
    block_on(owner.atomic_replace(
        ManagedChildKind::TerminalProofs,
        &ManagedName::new(format!("catalog-proof-{key}")).unwrap(),
        &[1; 32],
    ))
    .unwrap();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let claim = block_on(load_or_create_owner_catalog_claim(
        &mut owner,
        OwnerCatalogAuthorityReload {
            profile_user: principal.profile_user.clone(),
            durable_session_id: principal.durable_session_id.clone(),
            workspace_root: principal.workspace_root.clone(),
            transport_role: principal.transport_role,
            actor: ActorRole::Human,
        },
        &FixedEntropy::zeroed(),
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .expect("an existing pinned catalog claim does not need new entropy");
    assert_eq!(claim.principal, principal);
    assert_eq!(claim.actor, ActorRole::Human);
    assert_eq!(claim.proof.bytes(), &[1; 32]);
}
