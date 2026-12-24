use sha2::{Digest, Sha256};
use trogon_sandbox_contract::{DispatchAttemptId, WorkerId};

use crate::constants::{ATTEMPT_LABEL_HEX, ATTEMPT_NAME_PREFIX};

/// What finds the sandbox of one dispatch attempt in Modal: a tag value it is created with, and a sandbox name Modal
/// lets only one running sandbox hold. Both derive from the worker and the attempt alone, so a cleanup can find the
/// sandbox even when the allocation never recorded a receipt.
///
/// Modal allows tag values of up to 63 characters and names of up to 64 drawn from letters, digits, `-`, `_` and
/// `.`, while attempt ids reach 128 characters, so the label is a digest rather than the ids themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptLabel(String);

impl AttemptLabel {
    pub fn new(worker: &WorkerId, attempt: &DispatchAttemptId) -> Self {
        let digest = Sha256::new()
            .chain_update(worker.as_str())
            .chain_update([0])
            .chain_update(attempt.as_str())
            .finalize();
        let mut label = hex::encode(digest);
        label.truncate(ATTEMPT_LABEL_HEX);
        Self(label)
    }

    /// The value of the attempt tag.
    pub fn tag(&self) -> &str {
        &self.0
    }

    /// The sandbox name, which keeps a second running sandbox from being created for the same attempt.
    pub fn sandbox_name(&self) -> String {
        format!("{ATTEMPT_NAME_PREFIX}{}", self.0)
    }
}
