#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Application composition for trogonai.
//!
//! Lower crates implement agent turns, tools, permissions, sessions, and
//! provider protocols. This crate is the root that wires those capabilities
//! together without making a lower crate name a concrete tool.

#![forbid(unsafe_code)]

pub mod app;
pub mod app_input_runtime;
pub mod app_main_composition;
mod constants;
/// Terminal-free composition, owned by the composition crate so headless
/// front ends can share it.
pub use trogonai_harness_composition::{
    app_agent_runtime, app_auth_composition, app_bootstrap_runtime, app_callbacks, app_mcp_composition,
    app_mcp_menu_runtime, app_pending_submission_runtime, app_permission_runtime, app_session_runtime,
    app_skills_composition, app_submission_composition, background_task, command_effects, file_picker_frame,
    input_full_transcript_runtime, session_assembly, trace_report,
};
/// Provider routes and selection, owned by the interaction crate so a
/// headless front end can use them without the interactive application.
pub use trogonai_harness_interaction::{app_provider_runtime, app_provider_set};
pub mod app_render_runtime;
pub mod approval_render_requests;
pub mod full_transcript_surface;
pub mod launch_document;
pub mod retained_frame;
pub mod transcript_timeline;
