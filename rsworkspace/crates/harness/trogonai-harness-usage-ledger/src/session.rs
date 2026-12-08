//! A session's running account of what it spent, and what keeps it honest.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the ledger hands finished work to the publication, which in turn reads and updates the ledger it came from, so the coupling runs both ways by design"
    )
)]

mod constants;
use constants::TRACE_SCOPE;

pub mod checkpoint;
pub mod ledger;
pub mod live_context;
pub mod publication;
pub mod reconciliation;
pub mod recovery_authority;
pub mod sidecar;
pub mod usage;
pub mod workers;
