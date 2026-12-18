//! Reconciles persisted schedule events into one-shot JetStream wakeups.
//! At, Every, Cron and RRule share the same recorded delivery path.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "reconciliation resumes from the checkpoint it last wrote and a checkpoint records the reconciliation position it was taken at"
    )
)]

pub(crate) mod checkpoints;
pub(crate) mod execution_schedules;
pub(crate) mod reconciliation;
pub mod wakeup;
pub mod worker;

#[cfg(test)]
mod nats_execution_tests;

mod runtime;
pub use runtime::{ExecutionRuntime, ExecutionRuntimeError};
