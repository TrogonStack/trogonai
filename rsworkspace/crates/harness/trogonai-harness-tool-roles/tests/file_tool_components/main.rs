//! Claims about the file tools, held against the real components.
//!
//! Every file tool is a component, so a claim the native tools' tests used to
//! make is made here, through the real dispatcher, with the component reading
//! a memory filesystem through the host.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

mod bounds_tests;
mod concurrency_tests;
mod pattern_syntax_tests;
mod read_refusal_tests;
mod replay_policy_tests;
mod search_authority_tests;
mod search_cancellation_tests;
mod search_read_failures_tests;
