use crate::{CreateScheduleDecideError, PauseScheduleError, RemoveScheduleError, ResumeScheduleError};
use trogon_decider_nats_server::{FaultClass, status};
use trogonai_proto::google::rpc::Status;

pub(super) trait Refusal: std::error::Error {
    fn reason(&self) -> Option<&'static str>;

    fn status(&self) -> Status
    where
        Self: Sized,
    {
        match self.reason() {
            Some(reason) => status::rejected("scheduler.schedules", reason, self.to_string(), &[]),
            None => status::faulted(FaultClass::Internal, self),
        }
    }
}

impl Refusal for CreateScheduleDecideError {
    fn reason(&self) -> Option<&'static str> {
        match self {
            Self::AlreadyExists { .. } => Some("SCHEDULE_ALREADY_EXISTS"),
            Self::ScheduleDeleted { .. } => Some("SCHEDULE_DELETED"),
            Self::DurationConversion { .. } | Self::MissingStateValue | Self::UnknownStateValue { .. } => None,
        }
    }
}

impl Refusal for PauseScheduleError {
    fn reason(&self) -> Option<&'static str> {
        match self {
            Self::AlreadyPaused { .. } => Some("SCHEDULE_ALREADY_PAUSED"),
            Self::ScheduleNotFound { .. } => Some("SCHEDULE_NOT_FOUND"),
            Self::ScheduleDeleted { .. } => Some("SCHEDULE_DELETED"),
            Self::MissingStateValue | Self::UnknownStateValue { .. } => None,
        }
    }
}

impl Refusal for ResumeScheduleError {
    fn reason(&self) -> Option<&'static str> {
        match self {
            Self::AlreadyActive { .. } => Some("SCHEDULE_ALREADY_ACTIVE"),
            Self::AlreadyCompleted { .. } => Some("SCHEDULE_ALREADY_COMPLETED"),
            Self::ScheduleNotFound { .. } => Some("SCHEDULE_NOT_FOUND"),
            Self::ScheduleDeleted { .. } => Some("SCHEDULE_DELETED"),
            Self::MissingStateValue | Self::UnknownStateValue { .. } => None,
        }
    }
}

impl Refusal for RemoveScheduleError {
    fn reason(&self) -> Option<&'static str> {
        match self {
            Self::ScheduleNotFound { .. } => Some("SCHEDULE_NOT_FOUND"),
            Self::ScheduleDeleted { .. } => Some("SCHEDULE_DELETED"),
            Self::MissingStateValue | Self::UnknownStateValue { .. } => None,
        }
    }
}
