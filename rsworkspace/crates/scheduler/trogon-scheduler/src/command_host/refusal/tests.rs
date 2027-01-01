use super::*;
use trogon_scheduler_domain::domain::ScheduleId;

#[test]
fn domain_refusals_retain_their_public_reasons() {
    let id = ScheduleId::from(uuid::Uuid::from_u128(1));
    assert_eq!(
        CreateScheduleDecideError::AlreadyExists { id: id.clone() }.reason(),
        Some("SCHEDULE_ALREADY_EXISTS")
    );
    assert_eq!(
        PauseScheduleError::AlreadyPaused { id: id.clone() }.reason(),
        Some("SCHEDULE_ALREADY_PAUSED")
    );
    assert_eq!(
        ResumeScheduleError::AlreadyActive { id: id.clone() }.reason(),
        Some("SCHEDULE_ALREADY_ACTIVE")
    );
    assert_eq!(
        RemoveScheduleError::ScheduleNotFound { id }.reason(),
        Some("SCHEDULE_NOT_FOUND")
    );
}
