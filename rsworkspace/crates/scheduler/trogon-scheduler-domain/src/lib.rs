//! Wasm-clean scheduler decider domain (commands + shared state).
#![cfg_attr(dylint_lib = "trogon_dylint_lints", deny(redundant_error_mapping))]
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod commands;
pub mod constants;
#[cfg(feature = "runtime-snapshot")]
mod snapshot_policy;
mod subject;

pub use commands::CommandWireError;

pub use commands::domain::{self, LifecycleError};
pub use commands::{
    CreateSchedule, CreateScheduleDecideError, EvolveError, PauseSchedule, PauseScheduleError, RemoveSchedule,
    RemoveScheduleError, ResumeSchedule, ResumeScheduleError, ScheduleOutcome, ScheduleState, evolve,
};
