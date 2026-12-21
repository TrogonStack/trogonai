//! Live-run probes: Board asks the worker process that runs a claimed task
//! to answer over NATS before it offers that task's terminal.
//!
//! A recorded live run and an unexpired lease only show what a worker last
//! wrote. A probe reply shows that a process holding the run answers now,
//! and which run it holds, so Board can refuse a stale or mismatched one.

mod constants;

pub use constants::PROBE_SUBJECT_PREFIX;

use serde::{Deserialize, Serialize};

/// The subject the worker running `task` on `board` answers probes on.
/// Both IDs are hex-encoded so any ID forms exactly one subject token.
pub fn probe_subject(board: &str, task: &str) -> String {
    format!("{PROBE_SUBJECT_PREFIX}.{}.{}", hex(board), hex(task))
}

fn hex(value: &str) -> String {
    use std::fmt::Write as _;
    value
        .bytes()
        .fold(String::with_capacity(value.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// What Board asks. The worker echoes `nonce`, so a reply cannot be one
/// recorded for an earlier probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeRequest {
    pub nonce: String,
    pub board: String,
    pub task: String,
}

/// The run a worker process holds when it answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReply {
    pub nonce: String,
    pub board: String,
    pub task: String,
    /// The lease epoch and holder of the claim the process runs under.
    pub epoch: u64,
    pub holder: String,
    /// The agent session the process prompts.
    pub session: String,
    /// The process's current live-run snapshot.
    pub machine: String,
    pub agent: String,
    pub terminal: String,
    /// Identifies this worker process; a restarted worker answers with a new one.
    pub instance: String,
}

#[cfg(test)]
mod tests;
