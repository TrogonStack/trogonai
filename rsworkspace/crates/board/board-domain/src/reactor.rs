//! Process managers of the board reactors, one stream per board and reactor.
//!
//! A reactor observes a step of a lane (a schedule occurrence or a watcher feed cursor),
//! decides the command for it, and records that decision before it runs the command. A
//! reactor that crashes in between finds the issued command in the stream and runs the same
//! idempotent command again instead of deciding anew, so it never issues a different command
//! for a step it already decided.

use thiserror::Error;

mod command;
mod proto;
mod state;
#[cfg(test)]
mod tests;
mod values;

pub use command::{FailStep, IssueCommand, SettleStep};
pub use state::{ReactorSnapshotError, ReactorState};
pub use trogonai_board_coordination_proto::reactors::{ReactorEventCase, state_v1, v1};
pub use values::{Lane, Pending, Retry, StepCommand, StepOutcome};

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ReactorEvolveError {
    #[error("reactor event field {0} is invalid")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ReactorDecideError {
    /// The lane has a command in flight. The caller runs that command instead.
    #[error("lane has a command in flight for step {}", .0.step)]
    InFlight(Pending),
    /// The lane already settled the step.
    #[error("lane already settled the step")]
    Settled(Option<StepOutcome>),
    /// The lane moved past the step the command was decided on.
    #[error("lane moved past the observed step")]
    Stale,
}
