//! The local token ledger the runtime keeps for providers without usage reports.
//!
//! The runtime shows usage as each provider reports it, through `trogonai-harness-usage`. A provider
//! that reports no usage leaves the runtime to count tokens itself: [`local`] records
//! the answers such a sign-in's turns and subagent children receive and reads
//! them back for `/usage`. Compaction summaries, session titles and a tool's
//! own model calls are not recorded.

mod constants;
use constants::WRITE_CANNOT_FAIL;

pub mod generation;
pub mod local;
pub mod profile;
pub mod report;
