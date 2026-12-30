mod create_schedule;
pub mod domain;
mod pause_schedule;
mod proto_wire;
mod remove_schedule;
mod resume_schedule;
mod state;

pub use proto_wire::CommandWireError;

use trogonai_proto::scheduler::schedules::v1::ScheduleEvent;

pub use create_schedule::CreateScheduleDecideError;
pub use domain::generated::{CreateSchedule, PauseSchedule, RemoveSchedule, ResumeSchedule};
pub use pause_schedule::PauseScheduleError;
pub use remove_schedule::RemoveScheduleError;
pub use resume_schedule::ResumeScheduleError;
pub use state::{EvolveError, ScheduleOutcome, ScheduleState, evolve};

#[cfg(test)]
mod generated_tests;
