#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! What a sign-in has used, as its provider reports it.
//!
//! AI Gateway reports per-model usage, ChatGPT reports a Codex plan's limits
//! and activity, and Grok reports a plan's allowance and credits. Each answer
//! is kept in a private cache under `~/.trogonai-agent/usage-cache`, shared by every runtime
//! process signed in the same way. A provider that reports no usage falls back
//! to what the runtime recorded of its completions, through [`local::Ledger`].

pub mod cache;
pub mod codex;
pub mod credential;
pub mod dashboard;
pub mod day;
pub mod fetch;
pub mod grok;
pub mod host_authorized;
mod json;
pub mod local;
pub mod opencode;
pub mod output;
pub mod policy;
pub mod report;
pub mod view;

/// A provider answered with something that is not what it documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unexpected usage response")]
pub struct ParseError;
