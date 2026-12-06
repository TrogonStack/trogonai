//! The local token ledger the runtime keeps for providers without usage reports.
//!
//! The runtime shows usage as each provider reports it, through `trogonai-harness-usage`. A provider
//! that reports no usage leaves the runtime to count tokens itself: [`local`] records
//! the answers such a sign-in's turns and subagent children receive and reads
//! them back for `/usage`. Compaction summaries, session titles and a tool's
//! own model calls are not recorded.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "generation records and decodes what the report and the session ledger also describe, and both of those call back into its record codec and lookup outcomes, so the coupling runs both ways by design"
    )
)]

mod constants;
use constants::WRITE_CANNOT_FAIL;

pub mod generation;
pub mod local;
pub mod profile;
pub mod report;
pub mod session;
