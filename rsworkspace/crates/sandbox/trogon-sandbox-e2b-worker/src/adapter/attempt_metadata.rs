//! The metadata a created sandbox carries so a cleanup can find it without a recorded receipt.
//!
//! E2B names a sandbox only once its create call returns, so an attempt that fails or restarts before its receipt is
//! recorded leaves nothing to delete by id. The lease and attempt ids travel in the create request's metadata instead.

use std::collections::BTreeMap;

use trogon_sandbox_contract::{DispatchAttemptId, LeaseAttemptIdentity, LeaseError, LeaseId, SandboxTags};

use super::E2bProviderError;
use super::constants::{ATTEMPT_ID_METADATA_KEY, LEASE_ID_METADATA_KEY, RESERVED_METADATA_PREFIX};

/// The create request metadata: the lease tags plus the lease id, and the attempt id when the lease was dispatched.
/// Tags may not use the worker's `trogon.` key prefix.
pub(super) fn create_metadata(
    tags: &SandboxTags,
    lease_id: &LeaseId,
    assignment: Option<&LeaseAttemptIdentity>,
) -> Result<BTreeMap<String, String>, E2bProviderError> {
    if let Some((key, _)) = tags.iter().find(|(key, _)| key.starts_with(RESERVED_METADATA_PREFIX)) {
        return Err(LeaseError::InvalidSpec {
            reason: format!("lease tag {key} uses the {RESERVED_METADATA_PREFIX} prefix reserved for the worker"),
        }
        .into());
    }
    let mut metadata: BTreeMap<String, String> = tags
        .iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    metadata.extend(owner_metadata(
        lease_id,
        assignment.map(|identity| &identity.target.attempt_id),
    ));
    Ok(metadata)
}

/// The metadata every sandbox created for exactly this dispatch attempt carries.
pub(super) fn attempt_filter(identity: &LeaseAttemptIdentity) -> BTreeMap<String, String> {
    owner_metadata(&identity.lease_id, Some(&identity.target.attempt_id))
}

/// The metadata that ties a sandbox to its lease, and to its dispatch attempt when it has one.
fn owner_metadata(lease_id: &LeaseId, attempt: Option<&DispatchAttemptId>) -> BTreeMap<String, String> {
    let mut metadata = BTreeMap::from([(LEASE_ID_METADATA_KEY.to_owned(), lease_id.as_str().to_owned())]);
    if let Some(attempt) = attempt {
        metadata.insert(ATTEMPT_ID_METADATA_KEY.to_owned(), attempt.as_str().to_owned());
    }
    metadata
}
