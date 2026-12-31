pub mod domain;
mod occurrence_state;
mod record_schedule_occurrence;
mod schedule_next_occurrence;
mod snapshot;

pub use trogon_scheduler_domain::{
    CreateSchedule, CreateScheduleDecideError, EvolveError, PauseSchedule, PauseScheduleError, RemoveSchedule,
    RemoveScheduleError, ResumeSchedule, ResumeScheduleError, ScheduleOutcome,
};

pub use occurrence_state::{OccurrenceState, OccurrenceStateError};
pub use record_schedule_occurrence::{RecordScheduleOccurrence, RecordScheduleOccurrenceError};
pub use schedule_next_occurrence::{ScheduleNextOccurrence, ScheduleNextOccurrenceError};
