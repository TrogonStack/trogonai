use super::{MessageEnvelope, ScheduleEventDelivery, ScheduleEventSchedule, ScheduleEventStatus};

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleDetails {
    pub catchup_window: Option<std::time::Duration>,
    pub status: ScheduleEventStatus,
    pub schedule: ScheduleEventSchedule,
    pub delivery: ScheduleEventDelivery,
    pub message: MessageEnvelope,
}
