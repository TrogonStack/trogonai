//! A Board worker that hands each ready task to an agent over ACP on NATS.
//!
//! It claims one task at a time with `ClaimNext`, opens an agent session for
//! it (the agent `acp-host` serves under the configured prefix), sends the
//! task's thread as the prompt, and renews the claim while the turn runs.
//! When the turn ends it posts the agent's answer to the thread and completes
//! the task, or fails it when the turn did not end normally. Permission
//! requests are answered by a fixed [`PermissionPolicy`].

#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod agent_client;
mod constants;
mod prompt;
mod worker;

pub use agent_client::{PermissionPolicy, TaskClient};
pub use prompt::task_prompt;
pub use worker::{Turn, WorkerSettings, run, run_one};
