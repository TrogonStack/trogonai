//! Contract cases shared by every store implementation, so the in-memory store
//! and each durable store are held to the same behaviour.
//!
//! The case functions are named for the behaviour they assert, which is their
//! documentation.
#![allow(missing_docs)]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "contract cases are test code: a failed expectation is the test failing"
)]

pub mod claims;
pub mod journal_store;
pub mod scope_lifecycle;
pub mod worker_admission;

#[doc(hidden)]
pub use futures_executor::block_on;
