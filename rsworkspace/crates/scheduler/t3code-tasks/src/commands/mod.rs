//! The write side of the task aggregate: one decider per command.

mod bind_task_thread;
mod create_task;
mod disable_task;
pub mod domain;
mod enable_task;
mod finish_task_run;
mod record_timer_status;
mod refusal;
mod remove_task;
mod skip_task_occurrence;
mod start_task_run;
pub mod state;
mod update_task;

pub use bind_task_thread::BindTaskThread;
pub use create_task::CreateTask;
pub use disable_task::DisableTask;
pub use enable_task::EnableTask;
pub use finish_task_run::FinishTaskRun;
pub use record_timer_status::{RecordTimerStatus, TimerOutcome};
pub use refusal::TaskRefusalError;
pub use remove_task::RemoveTask;
pub use skip_task_occurrence::SkipTaskOccurrence;
pub use start_task_run::{RunSource, StartTaskRun};
pub use update_task::UpdateTask;

#[cfg(test)]
mod tests;
