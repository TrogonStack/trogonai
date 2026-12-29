//! Session sealing-lease issuer authorization.
//!
//! The issuer admits a request only when the delivered subject names an exact
//! live grant. Subject grammar follows ADR#0082 Decision 1 and the Files lease
//! wire shape in `docs/reference/files-sealing-leases.md`, specialized to the
//! Session event store:
//!
//! ```text
//! <tenant>.sealing.v1.lease.service.<principal_id>.SESSION_EVENTS.<seal|open>
//! ```
//!
//! Tenant, service principal, store and operation come from that subject alone.
//! Headers and request payload never authorize. [`SessionLeaseGrants`] holds a
//! trusted, capacity-bounded set of independent exact scopes; withdrawing one
//! generation never revives a previous handle, and a retained live lease
//! fences in-flight issuance with its invalidation revision and deadline.
//!
//! Production grants bind [`SessionLeaseGrants::from_watch`] to one Ready
//! health generation and re-check that watch on every install, retain, and
//! live fence so coalesced Unhealthy→Ready resumes cannot keep prior grants.

mod grants;
mod operation;
mod scope;

#[cfg(test)]
mod tests;

pub use grants::{
    LiveSessionLease, SessionLeaseAccessError, SessionLeaseGrantHandle, SessionLeaseGrants, SessionLeaseNotGranted,
};
pub use operation::{SessionLeaseOperation, SessionLeaseOperationError};
pub use scope::{SessionLeaseScope, SessionLeaseScopeError};

/// Literal store token in both the lease subject and the series id.
pub const SESSION_EVENTS_STORE: &str = "SESSION_EVENTS";
