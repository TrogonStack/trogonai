#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "a schedule is defined by the delivery and event value objects it holds and each of those is typed with the schedule vocabulary it belongs to"
    )
)]

pub(super) mod generated;
mod message;
mod schedule;
mod schedule_event_delivery;
mod schedule_event_sampling_source;
mod schedule_event_schedule;
mod schedule_id;

pub(super) use generated::ScheduleCreated;
pub use generated::StateValue as Lifecycle;
pub use generated::StateValueError as LifecycleError;
pub use generated::{SchedulePaused, ScheduleRemoved, ScheduleResumed, ScheduleStatus as ScheduleEventStatus};
pub use message::{
    HeaderName, HeaderValue, MessageContent, MessageContentType, MessageEnvelope, MessageHeader, MessageHeaders,
    MessageHeadersError,
};
use schedule::ScheduleMessage as Message;
pub use schedule::{
    CatchupWindow, CronExpression, CronExpressionError, Delivery, DeliveryRoute, DeliveryRouteError, EveryDuration,
    EveryDurationError, EveryStartsAt, EveryStartsAtError, RRuleDateTime, RRuleDateTimeError, RRuleExpression,
    RRuleExpressionError, RRuleTimezone, SamplingSource, SamplingSubject, SamplingSubjectError, Schedule,
    ScheduleError, ScheduleHeaders, ScheduleHeadersError, ScheduleMessage, ScheduleTimezone, TimeZone, TimeZoneError,
    TtlDuration, TtlDurationError, TzdbVersion, TzdbVersionError,
};
pub use schedule_event_delivery::ScheduleEventDelivery;
pub use schedule_event_sampling_source::ScheduleEventSamplingSource;
pub use schedule_event_schedule::ScheduleEventSchedule;
pub use schedule_id::{ScheduleId, ScheduleIdError};

#[expect(
    clippy::derivable_impls,
    reason = "the aggregate chooses the default independently of the generated oneof's declaration order"
)]
impl Default for ScheduleEventStatus {
    fn default() -> Self {
        Self::Scheduled
    }
}
