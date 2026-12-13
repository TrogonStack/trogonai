//! Writing a session's authority down, and reading it back.

use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_types::SessionId;

use crate::authority::{AuthorityGrant, HolderProof, OwnerCatalogAuthorityClaim};

use super::naming::authority_name;
use super::proof::{InvalidAuthorityRecordError, owner_catalog_verifier, proof_verifier};
use super::{
    AUTHORITY_SCHEMA_VERSION, AuthorityWire, MAX_RECORD_BYTES, OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION,
    OwnerCatalogAuthorityWire,
};

/// Why an authority could not be written.
#[derive(Debug, thiserror::Error)]
pub enum WriteAuthorityError {
    /// The capability could not put the bytes in place.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Why an authority could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum LoadAuthorityError {
    /// No authority is filed for that session.
    #[error("no authority is filed for that session")]
    NotFound,
    /// What was read back does not hang together as this session's authority.
    #[error(transparent)]
    Invalid(#[from] InvalidAuthorityRecordError),
    /// The capability could not reach the authority's bytes.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Puts `grant` down as `session_id`'s authority, replacing whatever was
/// there.
///
/// # Errors
///
/// Returns [`WriteAuthorityError::Store`] when the capability cannot put the bytes in
/// place.
pub(crate) async fn write_authority(
    capability: &mut SessionChildCapability,
    session_id: &SessionId,
    grant: &AuthorityGrant,
    proof: &HolderProof,
    revoked: bool,
) -> Result<(), WriteAuthorityError> {
    let wire = AuthorityWire {
        schema_version: AUTHORITY_SCHEMA_VERSION,
        session_id: session_id.clone(),
        grant: grant.clone(),
        verifier: proof_verifier(proof, grant),
        revoked,
    };
    #[expect(clippy::expect_used, reason = "an authority wire writes down")]
    let bytes = serde_json::to_vec(&wire).expect("an authority wire writes down");
    let name = ManagedName::new(authority_name(session_id))?;
    capability
        .atomic_replace(ManagedChildKind::TerminalState, &name, &bytes)
        .await?;
    Ok(())
}

/// Reads back what [`write_authority`] last put down for `session_id`.
///
/// # Errors
///
/// Returns [`LoadAuthorityError::NotFound`] when no authority is filed for
/// `session_id`, [`LoadAuthorityError::Invalid`] when what was read back does
/// not parse, does not carry the current schema version, or was not written for
/// `session_id`, and [`LoadAuthorityError::Store`] for every other capability
/// failure.
pub(crate) async fn load_authority(
    capability: &mut SessionChildCapability,
    session_id: &SessionId,
) -> Result<AuthorityWire, LoadAuthorityError> {
    let name = ManagedName::new(authority_name(session_id))?;
    let file = capability
        .open_file_read_only(ManagedChildKind::TerminalState, &name)
        .await
        .map_err(|error| match error {
            ChildStoreError::NotFound => LoadAuthorityError::NotFound,
            other => LoadAuthorityError::Store(other),
        })?;
    let bytes = file.read_to_end(MAX_RECORD_BYTES).await?;
    let wire: AuthorityWire = serde_json::from_slice(&bytes).map_err(|_| InvalidAuthorityRecordError)?;
    if wire.schema_version != AUTHORITY_SCHEMA_VERSION || &wire.session_id != session_id {
        return Err(InvalidAuthorityRecordError.into());
    }
    Ok(wire)
}

/// Puts `claim` down as `name`'s owner-catalog authority, replacing whatever
/// was there.
///
/// # Errors
///
/// Returns [`ChildStoreError`] when the capability cannot put the bytes in
/// place.
pub(crate) async fn write_owner_catalog_authority(
    capability: &mut SessionChildCapability,
    name: &str,
    claim: &OwnerCatalogAuthorityClaim,
) -> Result<(), ChildStoreError> {
    let wire = OwnerCatalogAuthorityWire {
        schema_version: OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION,
        principal: claim.principal.clone(),
        actor: claim.actor,
        verifier: owner_catalog_verifier(claim),
    };
    #[expect(clippy::expect_used, reason = "an owner-catalog authority wire writes down")]
    let bytes = serde_json::to_vec(&wire).expect("an owner-catalog authority wire writes down");
    let name = ManagedName::new(name.to_owned())?;
    capability
        .atomic_replace(ManagedChildKind::TerminalState, &name, &bytes)
        .await?;
    Ok(())
}

/// Why an owner-catalog authority could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum LoadOwnerCatalogAuthorityError {
    /// No owner-catalog authority is filed under that name.
    #[error("no owner-catalog authority is filed under that name")]
    NotFound,
    /// What was read back does not hang together as an owner-catalog
    /// authority.
    #[error("that owner-catalog authority does not hang together")]
    Invalid,
    /// The capability could not reach the authority's bytes.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Reads back what [`write_owner_catalog_authority`] last put down for
/// `name`.
///
/// # Errors
///
/// Returns [`LoadOwnerCatalogAuthorityError::NotFound`] when no authority is
/// filed under `name`, [`LoadOwnerCatalogAuthorityError::Invalid`] when what
/// was read back does not parse, does not carry the current schema version, or
/// carries a principal that does not hang together, and
/// [`LoadOwnerCatalogAuthorityError::Store`] for every other capability
/// failure.
pub(crate) async fn load_owner_catalog_authority(
    capability: &mut SessionChildCapability,
    name: &str,
) -> Result<OwnerCatalogAuthorityWire, LoadOwnerCatalogAuthorityError> {
    let name = ManagedName::new(name.to_owned())?;
    let file = capability
        .open_file_read_only(ManagedChildKind::TerminalState, &name)
        .await
        .map_err(|error| match error {
            ChildStoreError::NotFound => LoadOwnerCatalogAuthorityError::NotFound,
            other => LoadOwnerCatalogAuthorityError::Store(other),
        })?;
    let bytes = file.read_to_end(MAX_RECORD_BYTES).await?;
    let wire: OwnerCatalogAuthorityWire =
        serde_json::from_slice(&bytes).map_err(|_| LoadOwnerCatalogAuthorityError::Invalid)?;
    if wire.schema_version != OWNER_CATALOG_AUTHORITY_SCHEMA_VERSION {
        return Err(LoadOwnerCatalogAuthorityError::Invalid);
    }
    Ok(wire)
}

#[cfg(test)]
mod tests;
