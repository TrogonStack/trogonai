#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Agent Client Protocol: what an editor says to the runtime, and what the runtime says back.
//!
//! An editor drives the runtime over a pipe rather than a terminal, so everything an
//! interactive session would show a person has to be said as a frame instead:
//! what the model is doing, what it wants permission for, and what it changed.
//! The wire under that is one JSON-RPC object per line.

#![deny(unsafe_code)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the session, prompt, server and wire modules each name the others' types, so the coupling runs both ways by design"
    )
)]

pub mod active_session;
pub mod adopted_transcripts;
#[cfg(test)]
mod capability_conformance_tests;
pub mod checkpoint_context;
pub mod context_used;
pub mod durable_event_replay;
pub mod embedding;
pub mod execution_policy;
pub mod execution_replay;
pub mod external_inbox;
pub mod external_subscriptions;
#[cfg(test)]
mod fixture;
pub mod fork_registry;
pub mod history_turn_committer;
pub mod hooks;
pub mod hosted;
pub mod jsonrpc;
pub mod kernel_checkpoint;
#[cfg(test)]
mod language_session_tests;
pub mod legacy_url;
/// Compatibility alias for the historical Rust module name.
pub use hooks as libtrogonai_hooks;
pub mod mcp_broker;
pub mod mcp_servers;
pub mod mcp_session_prep;
pub mod mcp_session_seams;
pub mod native_sessions;
pub mod outbound;
pub mod portable_worker_host;
pub mod prompt;
pub mod prompt_hook_runner;
pub mod prompt_hooks;
pub mod prompt_lifecycle;
pub mod prompt_seam;
mod recorded_read_resume;
mod reply_usage;
pub mod resolved_credential;
#[cfg(test)]
mod schema_conformance_tests;
pub mod server;
pub mod session_backend;
pub mod session_host;
pub mod session_mcp;
pub mod sessions;
pub mod stdio;
pub mod steering;
pub mod subagent_authority;
pub mod subagent_backend;
pub mod task_contract;
pub mod tool_call_presentation;
#[cfg(test)]
mod v2_schema_conformance_tests;
pub mod wasm_sessions;
pub mod wire;
pub mod workspace_binding;

pub mod session_journal;

pub mod worker_handoff;
pub mod worker_scheduler;
