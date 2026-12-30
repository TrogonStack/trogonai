//! Managed provider-journal sealing-lease issuer authorization.
//!
//! The issuer admits a request only when the delivered subject names an exact
//! live grant. Subject grammar follows ADR#0082 Decision 1 and the Files lease
//! wire shape in `docs/reference/files-sealing-leases.md`, specialized to one
//! boot-pinned managed journal store:
//!
//! ```text
//! <tenant>.sealing.v1.lease.service.<principal_id>.PROVIDER_PRIMARY_COMPLETIONS.<seal|open>
//! <tenant>.sealing.v1.lease.service.<principal_id>.PROVIDER_SENDER_RECOVERIES.<seal|open>
//! ```
//!
//! Tenant, service principal, store and operation come from that subject alone.
//! Headers and request payload never authorize. [`JournalLeaseGrants`] holds a
//! trusted, capacity-bounded set of independent exact scopes for exactly one
//! [`JournalStore`]; a sibling store, Session, wildcards, and private routing
//! never match. Withdrawing one generation never revives a previous handle, and
//! a retained live lease fences in-flight issuance with its invalidation
//! revision and deadline.
//!
//! Production grants bind [`JournalLeaseGrants::from_watch`] to one Ready
//! health generation of the matching journal series and re-check that watch on
//! every install, retain, and live fence so coalesced Unhealthy→Ready resumes
//! cannot keep prior grants.

mod grants;
mod operation;
mod scope;

#[cfg(test)]
mod tests;

pub use grants::{
    JournalLeaseAccessError, JournalLeaseGrantHandle, JournalLeaseGrants, JournalLeaseNotGranted, LiveJournalLease,
};
pub use operation::{JournalLeaseOperation, JournalLeaseOperationError};
pub use scope::{JournalLeaseScope, JournalLeaseScopeError};
pub use trogon_key_custody::journal_generation::JournalStore;
