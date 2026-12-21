// Deep futures overflow 2 MiB tokio worker stacks in debug builds (#2541): box them.
#![cfg_attr(not(test), deny(clippy::large_futures))]
//! A Board worker that hands each ready task to an agent over ACP on NATS.
//!
//! It claims one task at a time with `ClaimNext`, opens an agent session for
//! it (the agent `acp-host` serves under the configured prefix), sends the
//! task's thread as the prompt, and renews the claim while the turn runs.
//! When the turn ends it posts the agent's answer to the thread and completes
//! the task, or fails it when the turn did not end normally. Permission
//! requests use [`PermissionPolicy`] unless a reviewer is supervising the turn.
//!
//! With a sandbox configured, each task instead runs in a sandbox lease of its
//! own, with an `acp-host` started for it (see [`sandbox`]).

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod agent_client;
pub mod board_permission;
mod constants;
pub mod lease_agent;
mod live_probe;
mod live_run;
pub mod permission;
mod prompt;
pub mod sandbox;
pub mod stdio_bridge;
mod worker;

pub use agent_client::{PermissionPolicy, TaskClient};
pub use board_permission::BoardPermissionResponder;
pub use constants::{AGENT_COMMAND_ENV, AGENT_PORT_ENV, DEFAULT_AGENT_PORT};
pub use permission::{
    PermissionBroker, PermissionChoice, PermissionError, PermissionIdentity, PermissionOption, PermissionResponder,
};
pub use prompt::task_prompt;
pub use sandbox::{SandboxRuntime, SandboxSettings, check_task_prefix, run_one_sandboxed, run_sandboxed};
pub use worker::{ClientEndedError, Turn, WorkerSettings, initialize_request, initialize_when_served, run, run_one};
