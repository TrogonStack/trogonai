//! Claims-required round trip per "Claims Required" (#requirement-claims)
//! and "AS Response" (#as-token-endpoint): when the AS returns
//! `202 Accepted` / `requirement=claims`, the PS POSTs a
//! [`ClaimsSubmission`] to the `Location` URL and the AS resumes evaluation
//! of the original request with those claims added.
//!
//! This module holds the minimal state needed to resume: the verified
//! request plus the PS issuer it came from. It intentionally does not model
//! `202`'s other requirement kinds (`interaction`, `approval`, `402`
//! payment) -- those extend trust itself (#ps-as-trust-establishment) rather
//! than feeding a policy decision, and are out of scope for this crate's
//! first slice (see `lib.rs` deviations).

use std::collections::HashMap;
use std::sync::Mutex;

use trogon_identity_types::aauth::federation::ClaimsSubmission;

use crate::trust::TrustedIssuer;
use crate::verify::VerifiedRequest;

/// Opaque identifier for a pending claims-required request, embedded in the
/// `Location` URL the AS returns on `202`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PendingRequestId(String);

impl PendingRequestId {
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One request awaiting a [`ClaimsSubmission`] from the PS.
pub struct PendingRequest {
    pub verified: VerifiedRequest,
    pub trust: TrustedIssuer,
}

/// How long a parked request is kept once its first token expires. Within
/// it a resume answers with that token's expiry error; past it the request
/// is gone and a resume answers like an unknown id. Both answers depend only
/// on the clock, never on whether other requests were parked meanwhile.
pub const EXPIRED_REQUEST_RETENTION_SECS: i64 = 300;

fn is_stale(parked: &PendingRequest, now: i64) -> bool {
    parked
        .verified
        .expires_at()
        .saturating_add(EXPIRED_REQUEST_RETENTION_SECS)
        <= now
}

/// In-memory store of requests parked on `requirement=claims`. Keyed by
/// [`PendingRequestId`]; `AccessServer` owns one instance per deployment.
#[derive(Default)]
pub struct PendingRequestStore {
    entries: Mutex<HashMap<PendingRequestId, PendingRequest>>,
}

impl PendingRequestStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Parks `entry` under `id`, first dropping every request expired for
    /// longer than [`EXPIRED_REQUEST_RETENTION_SECS`]: resuming one would be
    /// refused anyway, and a PS that never resumes would otherwise grow the
    /// store without bound.
    pub fn insert(&self, id: PendingRequestId, entry: PendingRequest, now: i64) {
        #[allow(clippy::unwrap_used)]
        // A poisoned mutex means a prior holder panicked mid-critical-section
        // elsewhere in this process; there is no safe recovery for pending
        // AS state at that point, so propagate the panic rather than
        // silently dropping the pending request.
        let mut guard = self.entries.lock().unwrap();
        guard.retain(|_, parked| !is_stale(parked, now));
        guard.insert(id, entry);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        #[allow(clippy::unwrap_used)]
        self.entries.lock().unwrap().len()
    }

    /// Remove and return the pending request. Consumes it so a
    /// [`ClaimsSubmission`] can only be applied once per `Location` URL.
    #[must_use]
    pub fn take(&self, id: &PendingRequestId) -> Option<PendingRequest> {
        #[allow(clippy::unwrap_used)]
        let mut guard = self.entries.lock().unwrap();
        guard.remove(id)
    }

    /// Remove and return the pending request only when `ps_iss` is the PS
    /// that parked it. A mismatch behaves exactly like an unknown id and
    /// leaves the entry in place, so a caller probing ids can neither take
    /// over nor burn another PS's claims-resume flow. A request expired for
    /// longer than [`EXPIRED_REQUEST_RETENTION_SECS`] is treated as gone,
    /// exactly as if a later [`Self::insert`] had already dropped it.
    #[must_use]
    pub fn take_for(&self, id: &PendingRequestId, ps_iss: &str, now: i64) -> Option<PendingRequest> {
        #[allow(clippy::unwrap_used)]
        let mut guard = self.entries.lock().unwrap();
        let parked = guard.get(id)?;
        if is_stale(parked, now) {
            guard.remove(id);
            return None;
        }
        if parked.trust.issuer().as_str() != ps_iss {
            return None;
        }
        guard.remove(id)
    }
}

/// Body accepted at the claims-resume endpoint, re-exported here so callers
/// of [`crate::server::AccessServer::resume_with_claims`] don't need a
/// separate import from `trogon-identity-types`.
pub type ResumeBody = ClaimsSubmission;

#[cfg(test)]
mod tests;
