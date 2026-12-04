use std::num::NonZeroU64;

use trogonai_harness_types::SessionId;

use crate::authority::{AuthorityGeneration, OwnerCatalogProof, TransportRole};
use crate::shell::Backend;
use crate::text::{AbsolutePath, AuthorityText};

use super::*;

fn principal() -> Principal {
    Principal {
        profile_user: AuthorityText::new("alice").expect("well-formed text"),
        durable_session_id: SessionId::new("sess-1").expect("well-formed session id"),
        workspace_root: AuthorityText::new("/work").expect("well-formed text"),
        cwd: AuthorityText::new("/work/dir").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend: Backend::Native,
        lifetime: TerminalLifetime::Session,
    }
}

fn owner_catalog_principal() -> OwnerCatalogPrincipal {
    OwnerCatalogPrincipal {
        profile_user: AuthorityText::new("alice").expect("well-formed text"),
        durable_session_id: SessionId::new("sess-1").expect("well-formed session id"),
        workspace_root: AbsolutePath::new("/work").expect("well-formed path"),
        transport_role: TransportRole::Interactive,
    }
}

fn grant(controls: AllowedControls, actor: ActorRole) -> AuthorityGrant {
    AuthorityGrant::new(principal(), actor, controls, AuthorityGeneration::first(), Vec::new())
        .expect("well-formed grant")
}

fn proof(byte: u8) -> HolderProof {
    HolderProof::new([byte; 32]).expect("non-empty proof")
}

fn owner_proof(byte: u8) -> OwnerCatalogProof {
    OwnerCatalogProof::new([byte; 32]).expect("non-empty proof")
}

#[test]
fn holder_verifier_pins_the_trogonai_digest_domain() {
    assert_eq!(
        proof_verifier(&proof(1), &grant(AllowedControls::READ, ActorRole::Human)).bytes(),
        &[
            9, 104, 181, 158, 93, 253, 50, 173, 193, 180, 160, 127, 198, 170, 157, 45, 164, 204, 181, 134, 137, 107,
            73, 126, 200, 50, 220, 212, 168, 7, 62, 203,
        ]
    );
}

#[test]
fn close_initiator_verifier_pins_the_trogonai_digest_domain() {
    let claim = AuthorityClaim {
        principal: principal(),
        actor: ActorRole::Human,
        generation: AuthorityGeneration::first(),
        proof: proof(1),
        process_owner: None,
    };
    assert_eq!(
        close_initiator_verifier(&claim).bytes(),
        &[
            49, 112, 184, 221, 122, 163, 86, 68, 235, 172, 173, 128, 71, 235, 78, 81, 35, 251, 225, 165, 134, 165, 2,
            241, 106, 46, 93, 168, 167, 199, 186, 170,
        ]
    );
}

#[test]
fn proof_verifier_depends_on_every_field_it_hashes() {
    let baseline = proof_verifier(&proof(1), &grant(AllowedControls::READ, ActorRole::Human));
    assert_ne!(
        baseline,
        proof_verifier(&proof(2), &grant(AllowedControls::READ, ActorRole::Human),),
        "a different proof must change the verifier"
    );
    assert_ne!(
        baseline,
        proof_verifier(&proof(1), &grant(AllowedControls::WRITE, ActorRole::Human),),
        "different controls must change the verifier"
    );
}

#[test]
fn close_initiator_verifier_covers_the_process_owner() {
    let base_claim = AuthorityClaim {
        principal: principal(),
        actor: ActorRole::Human,
        generation: AuthorityGeneration::first(),
        proof: proof(1),
        process_owner: None,
    };
    let mut with_owner = base_claim.clone();
    with_owner.process_owner = Some(crate::authority::ProcessOwner::new(42, "token").expect("well-formed owner"));
    assert_ne!(
        close_initiator_verifier(&base_claim),
        close_initiator_verifier(&with_owner),
        "carrying a process owner must change the verifier"
    );
}

#[test]
fn owner_catalog_key_is_sixty_four_lowercase_hex_digits() {
    let key = owner_catalog_key(&owner_catalog_principal(), ActorRole::Human);
    assert_eq!(64, key.len());
    assert!(key.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
}

#[test]
fn owner_catalog_key_depends_on_the_actor() {
    assert_ne!(
        owner_catalog_key(&owner_catalog_principal(), ActorRole::Human),
        owner_catalog_key(&owner_catalog_principal(), ActorRole::Agent)
    );
}

fn owner_catalog_claim() -> OwnerCatalogAuthorityClaim {
    OwnerCatalogAuthorityClaim {
        principal: owner_catalog_principal(),
        actor: ActorRole::Human,
        proof: owner_proof(1),
    }
}

fn owner_catalog_authority(claim: &OwnerCatalogAuthorityClaim) -> OwnerCatalogAuthorityWire {
    OwnerCatalogAuthorityWire {
        schema_version: super::super::OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION,
        principal: claim.principal.clone(),
        actor: claim.actor,
        verifier: owner_catalog_verifier(claim),
    }
}

#[test]
fn a_claim_matching_its_written_authority_verifies() {
    let claim = owner_catalog_claim();
    let authority = owner_catalog_authority(&claim);
    assert_eq!(Ok(()), verify_owner_catalog_authority(&authority, &claim));
}

#[test]
fn a_claim_for_a_different_principal_is_a_mismatch() {
    let claim = owner_catalog_claim();
    let authority = owner_catalog_authority(&claim);
    let mut other = claim;
    other.principal.profile_user = AuthorityText::new("mallory").expect("well-formed text");
    assert_eq!(
        Err(InvalidOwnerCatalogClaimError::PrincipalMismatch),
        verify_owner_catalog_authority(&authority, &other)
    );
}

#[test]
fn a_claim_with_the_wrong_proof_fails_the_verifier_not_the_principal_check() {
    let claim = owner_catalog_claim();
    let authority = owner_catalog_authority(&claim);
    let mut wrong_proof = claim;
    wrong_proof.proof = owner_proof(9);
    assert_eq!(
        Err(InvalidOwnerCatalogClaimError::InvalidHolderProof),
        verify_owner_catalog_authority(&authority, &wrong_proof)
    );
}

#[test]
fn owner_catalog_scope_matches_every_scoping_field() {
    let owner = owner_catalog_principal();
    assert!(owner_catalog_scope_matches(&owner, &principal()));

    let mut different_workspace = owner.clone();
    different_workspace.workspace_root = AbsolutePath::new("/elsewhere").expect("well-formed path");
    assert!(!owner_catalog_scope_matches(&different_workspace, &principal()));
}

fn authority_wire(revoked: bool) -> AuthorityWire {
    AuthorityWire {
        schema_version: super::super::AUTHORITY_SCHEMA_VERSION,
        session_id: SessionId::new("sess-1").expect("well-formed session id"),
        grant: grant(AllowedControls::full(), ActorRole::Human),
        verifier: CheckpointChecksum::from_bytes([0; 32]),
        revoked,
    }
}

fn cursor(segment: u64, offset: u64) -> crate::cursor::RawCursor {
    crate::cursor::RawCursor::new(NonZeroU64::new(segment).expect("nonzero"), offset)
}

fn record_for(session_id: &SessionId, authority: &AuthorityWire) -> Record {
    let grant_principal = authority.grant.principal();
    Record {
        session_id: session_id.clone(),
        owner_session_id: grant_principal.durable_session_id.clone(),
        host_identity: "host".to_owned(),
        backend_identity: "backend".to_owned(),
        shell: "/bin/zsh".to_owned(),
        cwd: grant_principal.cwd.as_str().to_owned(),
        command: None,
        timeout_ms: None,
        timeout_at_ms: None,
        timed_out: false,
        backend: grant_principal.backend,
        lifecycle: crate::lifecycle::Lifecycle::Running,
        attention: crate::attention::AttentionState::idle(),
        dimensions: crate::render::Dimensions::new(24, 80).expect("a size within bound"),
        pid: None,
        process_token: None,
        takeover_owner_pid: None,
        takeover_owner_process_token: None,
        output_cursor: cursor(1, 0),
        available_from: cursor(1, 0),
        raw_gap: None,
        raw_replay_exact: true,
        screen_recovery: crate::checkpoint::ScreenRecovery::Unavailable(
            crate::checkpoint::ScreenUnavailableReason::Missing,
        ),
        checkpoint_payload_bytes: 0,
        journal_payload_bytes: 0,
        journal_files: Vec::new(),
        journal_cleanup_through: 0,
        checkpoint_generation: 0,
        checkpoint_cleanup_generation: None,
        next_event_id: 1,
        acknowledged_event_id: 0,
        event_gap_through: 0,
        event_cleanup_through: 0,
        monitor_count: 0,
        authority_generation: authority.grant.generation(),
        authority_revoked: authority.revoked,
        termination: None,
        created_at_ms: 0,
        updated_at_ms: 0,
    }
}

#[test]
fn validate_recovery_principal_rejects_a_relative_workspace_root() {
    let mut relative_principal = principal();
    relative_principal.workspace_root = AuthorityText::new("relative").expect("well-formed text");
    let mut authority = authority_wire(false);
    authority.grant = AuthorityGrant::new(
        relative_principal,
        ActorRole::Human,
        AllowedControls::full(),
        AuthorityGeneration::first(),
        Vec::new(),
    )
    .expect("well-formed grant");
    let record = record_for(&authority.session_id, &authority);
    assert_eq!(
        Err(InvalidAuthorityRecordError),
        validate_recovery_principal(&record, &authority)
    );
}

#[test]
fn validate_recovery_authority_rejects_a_stale_generation() {
    let authority = authority_wire(false);
    let mut record = record_for(&authority.session_id, &authority);
    record.authority_generation = AuthorityGeneration::first()
        .next()
        .expect("a generation follows the first");
    assert_eq!(
        Err(InvalidAuthorityRecordError),
        validate_recovery_authority(&record, &authority)
    );
}

#[test]
fn catalog_authorization_grants_nothing_once_revoked() {
    let authority = authority_wire(true);
    let record = record_for(&authority.session_id, &authority);
    let result = catalog_authorization(&record, &authority, ActorRole::Human);
    assert_eq!(AllowedControls::NONE, result.controls);
}

#[test]
fn catalog_authorization_grants_the_holders_own_controls() {
    let authority = authority_wire(false);
    let record = record_for(&authority.session_id, &authority);
    let result = catalog_authorization(&record, &authority, ActorRole::Human);
    assert_eq!(AllowedControls::full(), result.controls);
}

#[test]
fn catalog_authorization_refuses_an_actor_the_grant_was_not_written_for() {
    let authority = authority_wire(false);
    let record = record_for(&authority.session_id, &authority);
    let result = catalog_authorization(&record, &authority, ActorRole::Agent);
    assert_eq!(AllowedControls::NONE, result.controls);
}
