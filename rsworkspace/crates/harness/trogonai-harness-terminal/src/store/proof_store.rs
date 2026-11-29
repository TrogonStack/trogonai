//! Writing a session's holder proof down, and reading it back.
//!
//! Neither reference read function distinguishes a proof that overflows the
//! read from any other capability failure the way [`super::record_store`]'s
//! `load_record` does for [`super::MAX_RECORD_BYTES`]: `read_proof` and
//! `read_owner_catalog_proof` both read with a 33-byte ceiling and fold
//! anything past that, along with every other capability failure, into the
//! same generic case. Only a result that came back in bounds but is not
//! exactly 32 bytes, or is 32 zero bytes, is named as its own error.

use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_types::SessionId;

use crate::authority::{HolderProof, OwnerCatalogProof};

use super::naming::proof_name;

/// Why a proof could not be read back.
#[derive(Debug, thiserror::Error)]
pub enum ReadProofError {
    /// No proof is filed under that name.
    #[error("no proof is filed under that name")]
    NotFound,
    /// What was read back is not a well-formed proof.
    #[error("that is not a well-formed proof")]
    Invalid,
    /// The capability could not reach the proof's bytes.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

fn proof_from_bytes(bytes: Vec<u8>) -> Result<[u8; 32], ReadProofError> {
    bytes.try_into().map_err(|_| ReadProofError::Invalid)
}

/// Puts `proof` down under `session_id`'s own name, replacing whatever was
/// there.
///
/// # Errors
///
/// Returns [`ChildStoreError`] when the capability cannot put the bytes in
/// place.
pub(crate) async fn write_proof(
    capability: &mut SessionChildCapability,
    session_id: &SessionId,
    proof: &HolderProof,
) -> Result<(), ChildStoreError> {
    let name = ManagedName::new(proof_name(session_id))?;
    capability
        .atomic_replace(ManagedChildKind::TerminalProofs, &name, proof.bytes())
        .await?;
    Ok(())
}

/// Reads back what [`write_proof`] last put down for `session_id`.
///
/// # Errors
///
/// Returns [`ReadProofError::NotFound`] when no proof is filed for
/// `session_id`, [`ReadProofError::Invalid`] when what is filed is not
/// exactly 32 non-zero bytes, and [`ReadProofError::Store`] for every other
/// capability failure, including one whose bytes ran past what this read
/// tolerates.
pub(crate) async fn read_proof(
    capability: &mut SessionChildCapability,
    session_id: &SessionId,
) -> Result<HolderProof, ReadProofError> {
    let name = ManagedName::new(proof_name(session_id))?;
    let file = capability
        .open_file_read_only(ManagedChildKind::TerminalProofs, &name)
        .await
        .map_err(|error| match error {
            ChildStoreError::NotFound => ReadProofError::NotFound,
            other => ReadProofError::Store(other),
        })?;
    let bytes = proof_from_bytes(file.read_to_end(33).await?)?;
    HolderProof::new(bytes).map_err(|_| ReadProofError::Invalid)
}

/// Puts `proof` down under `name`, replacing whatever was there.
///
/// # Errors
///
/// Returns [`ChildStoreError`] when the capability cannot put the bytes in
/// place.
pub(crate) async fn write_owner_catalog_proof(
    capability: &mut SessionChildCapability,
    name: &str,
    proof: &OwnerCatalogProof,
) -> Result<(), ChildStoreError> {
    let name = ManagedName::new(name.to_owned())?;
    capability
        .atomic_replace(ManagedChildKind::TerminalProofs, &name, proof.bytes())
        .await?;
    Ok(())
}

/// Reads back what [`write_owner_catalog_proof`] last put down for `name`.
///
/// # Errors
///
/// Returns [`ReadProofError::NotFound`] when no proof is filed under `name`,
/// [`ReadProofError::Invalid`] when what is filed is not exactly 32 non-zero
/// bytes, and [`ReadProofError::Store`] for every other capability failure.
pub(crate) async fn read_owner_catalog_proof(
    capability: &mut SessionChildCapability,
    name: &str,
) -> Result<OwnerCatalogProof, ReadProofError> {
    let name = ManagedName::new(name.to_owned())?;
    let file = capability
        .open_file_read_only(ManagedChildKind::TerminalProofs, &name)
        .await
        .map_err(|error| match error {
            ChildStoreError::NotFound => ReadProofError::NotFound,
            other => ReadProofError::Store(other),
        })?;
    let bytes = proof_from_bytes(file.read_to_end(33).await?)?;
    OwnerCatalogProof::new(bytes).map_err(|_| ReadProofError::Invalid)
}

#[cfg(test)]
mod tests;
