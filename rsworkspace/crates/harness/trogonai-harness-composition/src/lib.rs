#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Front-end composition every trogonai surface shares.
//!
//! Startup order, per-turn agent snapshots, session transitions, MCP and
//! skills wiring, permission preferences, auth, prompt submission,
//! background tasks, command effects and `/trace` reports. None of it draws a
//! terminal, so headless front ends use it without linking the interactive
//! application in `trogonai-harness-core`.

#![forbid(unsafe_code)]

pub mod app_agent_runtime;
pub mod app_auth_composition;
pub mod app_bootstrap_runtime;
pub mod app_callbacks;
pub mod app_mcp_composition;
pub mod app_mcp_menu_runtime;
pub mod app_pending_submission_runtime;
pub mod app_session_runtime;
pub mod app_skills_composition;
pub mod app_submission_composition;
pub mod background_task;
pub mod command_effects;
mod constants;
pub mod file_picker_frame;
pub mod input_full_transcript_runtime;
pub mod session_assembly;
pub mod trace_report;
