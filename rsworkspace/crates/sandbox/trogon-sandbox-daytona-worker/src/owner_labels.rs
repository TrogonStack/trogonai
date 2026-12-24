use std::collections::BTreeMap;

use trogon_sandbox_contract::{DispatchAttemptId, LeaseId};

use crate::constants::{ATTEMPT_LABEL, LEASE_LABEL};

/// The labels that tie a sandbox to its lease, and to its dispatch attempt when it has one, so a cleanup that never
/// learned the sandbox's id can still find it.
pub(crate) fn owner_labels(lease_id: &LeaseId, attempt: Option<&DispatchAttemptId>) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::from([(LEASE_LABEL.to_owned(), lease_id.as_str().to_owned())]);
    if let Some(attempt) = attempt {
        labels.insert(ATTEMPT_LABEL.to_owned(), attempt.as_str().to_owned());
    }
    labels
}
