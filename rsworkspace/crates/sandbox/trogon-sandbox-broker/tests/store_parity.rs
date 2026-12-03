//! Runs random operation sequences against the in-memory and NATS KV versions of a store and requires the same
//! answers from both.
//!
//! Broker tests mostly use the in-memory stores, so they are only as good as the match to what production runs.
//! `PROPTEST_CASES` scales the number of sequences; each test runs a quarter of it, because every step is a
//! round trip to NATS. A failure prints the shortest failing sequence: pin it as an ordinary test.

#[path = "store_parity_support/operation_store_tests.rs"]
mod operation_store_tests;
#[path = "store_parity_support/quota_store_tests.rs"]
mod quota_store_tests;
#[path = "store_parity_support/runner.rs"]
mod runner;
#[path = "snapshot_registration_support/mod.rs"]
mod snapshot_registration_support;
