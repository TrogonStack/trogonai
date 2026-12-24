// Deep futures overflow 2 MiB tokio worker stacks in debug builds (#2541): box them.
#![cfg_attr(not(test), deny(clippy::large_futures))]
//! A one-command, end-to-end demo of an autonomous Board task.
//!
//! The demo serves a Board gateway in-process, queues one task, and lets
//! `board-acp-worker` hand it to `trogonai-agent` through `acp-host`. The agent
//! runs sealed: an empty environment, a throwaway home, a scripted local model,
//! and on macOS a Seatbelt profile that blocks the network and the developer's
//! credential files.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

pub mod board;
pub mod constants;
pub mod dev;
pub mod model;
pub mod run;
pub mod seal;
