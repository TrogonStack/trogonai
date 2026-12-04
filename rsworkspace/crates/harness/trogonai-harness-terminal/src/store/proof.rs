//! Who a session's authority belongs to, and what a caller must show to hold
//! it.
//!
//! `verify_owner_catalog_claim`'s own body lives on
//! [`ProfileStore::verify_owner_catalog_claim`](super::profile_store::ProfileStore::verify_owner_catalog_claim),
//! since every line past `claim.validate()` opens a `ProfileStore`
//! capability and reads a file through it; a `DurableSession` reaches that
//! through the `OwnerCatalogVerifier` seam in `durable_session.rs`, the same
//! way it reaches its profile's capacity.
//! What belongs in this module is the piece `ProfileStore` calls back into:
//! [`owner_catalog_verifier`] and [`verify_owner_catalog_authority`].

use sha2::{Digest, Sha256};

use crate::attention::ActorRole;
use crate::authority::{
    AllowedControls, AuthorityClaim, AuthorityGrant, HolderProof, OwnerCatalogAuthorityClaim, OwnerCatalogPrincipal,
    Principal, TerminalLifetime,
};
use crate::checkpoint::CheckpointChecksum;
use crate::monitor::{MonitorLifetime, NotifySchedule};

use super::{AuthorityWire, OwnerCatalogAuthorityWire, Record};

/// What one actor may ask of a session, having been checked against its
/// authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Authorization {
    /// Which side of the session asked.
    pub actor: ActorRole,
    /// What it may ask.
    pub controls: AllowedControls,
}

fn actor_tag_name(actor: ActorRole) -> &'static str {
    match actor {
        ActorRole::Human => "human",
        ActorRole::Agent => "agent",
    }
}

fn terminal_lifetime_tag_name(lifetime: TerminalLifetime) -> &'static str {
    match lifetime {
        TerminalLifetime::Session => "session",
    }
}

fn hash_u64(hash: &mut Sha256, value: u64) {
    hash.update(value.to_le_bytes());
}

fn hash_text(hash: &mut Sha256, value: &str) {
    hash_u64(hash, value.len() as u64);
    hash.update(value.as_bytes());
}

fn hash_allowed_controls(hash: &mut Sha256, controls: AllowedControls) {
    let bits: u16 = [
        AllowedControls::READ,
        AllowedControls::SCREEN,
        AllowedControls::WRITE,
        AllowedControls::WAIT,
        AllowedControls::MONITOR,
        AllowedControls::INSPECT,
        AllowedControls::LIST,
        AllowedControls::RESIZE,
        AllowedControls::SIGNAL,
        AllowedControls::CLOSE,
    ]
    .iter()
    .enumerate()
    .fold(0u16, |bits, (index, control)| {
        if controls.intersect(*control) == *control {
            bits | (1 << index)
        } else {
            bits
        }
    });
    hash.update(bits.to_le_bytes());
}

fn hash_monitor_notify(hash: &mut Sha256, schedule: NotifySchedule) {
    match schedule {
        NotifySchedule::OnMatch => hash.update(b"on_match"),
        NotifySchedule::OnStateChange => hash.update(b"on_state_change"),
        NotifySchedule::OnExit => hash.update(b"on_exit"),
        NotifySchedule::EveryCheck => hash.update(b"every_check"),
        NotifySchedule::EveryNChecks(count) => {
            hash.update(b"every_n_checks");
            hash_u64(hash, u64::from(count.get()));
        }
        NotifySchedule::Interval(schedule) => {
            hash.update(b"interval");
            hash_u64(hash, schedule.interval_ms());
        }
    }
}

fn hash_monitor_lifetime(hash: &mut Sha256, lifetime: MonitorLifetime) {
    match lifetime {
        MonitorLifetime::UntilMatch => hash.update(b"until_match"),
        MonitorLifetime::UntilSessionEnd => hash.update(b"until_session_end"),
        MonitorLifetime::DurationMs(duration_ms) => {
            hash.update(b"duration_ms");
            hash_u64(hash, duration_ms.get());
        }
    }
}

/// What a caller who holds `grant` must show to prove it.
#[must_use]
pub(crate) fn proof_verifier(proof: &HolderProof, grant: &AuthorityGrant) -> CheckpointChecksum {
    let mut hash = Sha256::new();
    hash.update(b"trogonai.terminal.holder-proof.v2\x00");
    hash.update(proof.bytes());
    hash_u64(&mut hash, grant.generation().value());
    hash.update(actor_tag_name(grant.actor()).as_bytes());
    let principal = grant.principal();
    hash.update(principal.transport_role.label().as_bytes());
    hash.update(principal.backend.label().as_bytes());
    hash.update(terminal_lifetime_tag_name(principal.lifetime).as_bytes());
    hash_text(&mut hash, principal.profile_user.as_str());
    hash_text(&mut hash, principal.durable_session_id.as_str());
    hash_text(&mut hash, principal.workspace_root.as_str());
    hash_text(&mut hash, principal.cwd.as_str());
    hash_allowed_controls(&mut hash, grant.controls());
    hash_u64(&mut hash, grant.repeated_probes().len() as u64);
    for probe in grant.repeated_probes() {
        hash_text(&mut hash, probe.command.as_str());
        hash_text(&mut hash, probe.cwd.as_str());
        hash_u64(&mut hash, probe.check_schedule.interval_ms());
        hash_monitor_notify(&mut hash, probe.notify_schedule);
        hash_monitor_lifetime(&mut hash, probe.lifetime);
    }
    CheckpointChecksum::from_bytes(hash.finalize().into())
}

/// What a caller who claims to be closing a session must show to prove it.
///
/// Unlike [`proof_verifier`], every field here goes through [`hash_text`],
/// length-prefixed, including the five that `proof_verifier` hashes raw. The
/// reference uses one convention in one function and the other in the other;
/// this keeps both exactly as written rather than reconciling them.
#[must_use]
pub(crate) fn close_initiator_verifier(claim: &AuthorityClaim) -> CheckpointChecksum {
    let mut hash = Sha256::new();
    hash.update(b"trogonai.terminal.close-initiator.v2\x00");
    hash.update(claim.proof.bytes());
    hash_u64(&mut hash, claim.generation.value());
    hash_text(&mut hash, actor_tag_name(claim.actor));
    hash_text(&mut hash, claim.principal.transport_role.label());
    hash_text(&mut hash, claim.principal.backend.label());
    hash_text(&mut hash, terminal_lifetime_tag_name(claim.principal.lifetime));
    hash_text(&mut hash, claim.principal.profile_user.as_str());
    hash_text(&mut hash, claim.principal.durable_session_id.as_str());
    hash_text(&mut hash, claim.principal.workspace_root.as_str());
    hash_text(&mut hash, claim.principal.cwd.as_str());
    if let Some(owner) = &claim.process_owner {
        hash.update(b"\x01");
        hash_u64(&mut hash, owner.pid() as u64);
        hash_text(&mut hash, owner.token());
    } else {
        hash.update(b"\x00");
    }
    CheckpointChecksum::from_bytes(hash.finalize().into())
}

/// The name a principal's owner-catalog entry is filed under: sixty four hex
/// digits of a fingerprint over who it is.
#[must_use]
pub(crate) fn owner_catalog_key(principal: &OwnerCatalogPrincipal, actor: ActorRole) -> String {
    let mut hash = Sha256::new();
    hash.update(b"trogonai.terminal.owner-catalog-key.v2\x00");
    hash.update(actor_tag_name(actor).as_bytes());
    hash.update(principal.transport_role.label().as_bytes());
    hash_text(&mut hash, principal.profile_user.as_str());
    hash_text(&mut hash, principal.durable_session_id.as_str());
    hash_text(&mut hash, principal.workspace_root.as_str());
    let digest: [u8; 32] = hash.finalize().into();
    trogonai_harness_types::hex::encode(&digest)
}

/// What a caller who claims an owner-catalog entry must show to prove it.
#[must_use]
pub(crate) fn owner_catalog_verifier(claim: &OwnerCatalogAuthorityClaim) -> CheckpointChecksum {
    let mut hash = Sha256::new();
    hash.update(b"trogonai.terminal.owner-catalog-proof.v2\x00");
    hash.update(claim.proof.bytes());
    hash.update(actor_tag_name(claim.actor).as_bytes());
    hash.update(claim.principal.transport_role.label().as_bytes());
    hash_text(&mut hash, claim.principal.profile_user.as_str());
    hash_text(&mut hash, claim.principal.durable_session_id.as_str());
    hash_text(&mut hash, claim.principal.workspace_root.as_str());
    CheckpointChecksum::from_bytes(hash.finalize().into())
}

/// A claim against a written-down owner-catalog authority does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidOwnerCatalogClaimError {
    /// The claim is not for the principal the authority was written for.
    #[error("that owner-catalog claim is not for this principal")]
    PrincipalMismatch,
    /// The claim's proof does not match what the authority was written under.
    #[error("that owner-catalog claim does not hold the right proof")]
    InvalidHolderProof,
}

/// The name [`InvalidOwnerCatalogClaimError`] had before every error type ended in `Error`.
pub type InvalidOwnerCatalogClaim = InvalidOwnerCatalogClaimError;

/// Whether `claim` is entitled to act as the holder `authority` was written
/// for.
///
/// # Errors
///
/// [`InvalidOwnerCatalogClaimError`] when the claim is for a different principal
/// or actor than the authority was written for, or its proof does not match.
pub(crate) fn verify_owner_catalog_authority(
    authority: &OwnerCatalogAuthorityWire,
    claim: &OwnerCatalogAuthorityClaim,
) -> Result<(), InvalidOwnerCatalogClaimError> {
    if authority.principal != claim.principal || authority.actor != claim.actor {
        return Err(InvalidOwnerCatalogClaimError::PrincipalMismatch);
    }
    if owner_catalog_verifier(claim) != authority.verifier {
        return Err(InvalidOwnerCatalogClaimError::InvalidHolderProof);
    }
    Ok(())
}

/// Whether an owner-catalog principal and a terminal's own principal name the
/// same session.
#[must_use]
pub(crate) fn owner_catalog_scope_matches(owner: &OwnerCatalogPrincipal, terminal: &Principal) -> bool {
    owner.profile_user.as_str() == terminal.profile_user.as_str()
        && owner.durable_session_id == terminal.durable_session_id
        && owner.workspace_root.as_str() == terminal.workspace_root.as_str()
        && owner.transport_role == terminal.transport_role
}

/// A stored terminal record's authority does not hang together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("that terminal record's authority does not hang together")]
pub struct InvalidAuthorityRecordError;

/// The name [`InvalidAuthorityRecordError`] had before every error type ended in `Error`.
pub type InvalidAuthorityRecord = InvalidAuthorityRecordError;

/// Whether `authority`'s principal is one this record could have been opened
/// under.
///
/// # Errors
///
/// [`InvalidAuthorityRecordError`] when the record and the authority's principal disagree about the
/// session, the owning session, the working directory or the backend; when the principal's
/// lifetime is not [`TerminalLifetime::Session`]; or when the principal's workspace root is not
/// an absolute path.
pub(crate) fn validate_recovery_principal(
    record: &Record,
    authority: &AuthorityWire,
) -> Result<(), InvalidAuthorityRecordError> {
    let principal = authority.grant.principal();
    if record.session_id != authority.session_id
        || record.owner_session_id != principal.durable_session_id
        || record.cwd != principal.cwd.as_str()
        || record.backend != principal.backend
        || principal.lifetime != TerminalLifetime::Session
        || !principal.workspace_root.as_str().starts_with('/')
    {
        return Err(InvalidAuthorityRecordError);
    }
    Ok(())
}

/// Whether `authority` is one this record could have been recovered under.
///
/// # Errors
///
/// [`InvalidAuthorityRecordError`] under every condition [`validate_recovery_principal`]
/// reports, or when the record and the authority disagree about the
/// generation or the revoked flag.
pub(crate) fn validate_recovery_authority(
    record: &Record,
    authority: &AuthorityWire,
) -> Result<(), InvalidAuthorityRecordError> {
    validate_recovery_principal(record, authority)?;
    if record.authority_generation.value() != authority.grant.generation().value()
        || record.authority_revoked != authority.revoked
    {
        return Err(InvalidAuthorityRecordError);
    }
    Ok(())
}

/// What `actor` may ask of `record`, given `authority`.
///
/// A revoked record or authority grants nothing. Every other actor gets
/// exactly what the grant says, or nothing if the grant belongs to someone
/// else.
#[must_use]
pub(crate) fn catalog_authorization(record: &Record, authority: &AuthorityWire, actor: ActorRole) -> Authorization {
    if record.authority_revoked || authority.revoked {
        return Authorization {
            actor,
            controls: AllowedControls::NONE,
        };
    }
    if authority.grant.actor() != actor {
        return Authorization {
            actor,
            controls: AllowedControls::NONE,
        };
    }
    Authorization {
        actor,
        controls: authority.grant.controls(),
    }
}

#[cfg(test)]
mod tests;
