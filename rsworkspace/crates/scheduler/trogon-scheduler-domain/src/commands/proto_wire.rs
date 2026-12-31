//! Scheduler wire conversions shared by the generated command adapters.

mod generated;

use trogonai_base_proto::convert::{
    DurationConversionError as EncodeError, TimestampConversionError, datetime_from_timestamp, duration_from_std,
    std_from_duration,
};
use trogonai_base_proto::trogon::content::v1alpha1 as content_v1alpha1;
use trogonai_scheduler_proto::{state_v1 as state_wire, v1};
use v1 as wire;

use super::domain::{
    CatchupWindow, Delivery, DeliveryRoute, EveryDuration, EveryStartsAt, MessageContent, MessageEnvelope,
    MessageHeaders, RRuleDateTime, RRuleExpression, RRuleTimezone, SamplingSource, SamplingSubject, Schedule,
    ScheduleEventDelivery, ScheduleEventSchedule, ScheduleHeaders, ScheduleMessage, TtlDuration,
};
#[cfg(test)]
use super::{CreateSchedule, PauseSchedule, RemoveSchedule, ResumeSchedule, domain::ScheduleEventStatus};

#[derive(Debug, thiserror::Error)]
pub enum CommandWireError {
    #[error("missing required field: {0}")]
    MissingField(&'static str),
    #[error("invalid schedule id: {0}")]
    InvalidScheduleId(#[from] super::domain::ScheduleIdError),
    #[error("invalid schedule status")]
    InvalidStatus,
    #[error("invalid schedule definition: {0}")]
    InvalidSchedule(#[from] super::domain::ScheduleError),
    #[error("invalid delivery route: {0}")]
    InvalidDeliveryRoute(#[from] super::domain::DeliveryRouteError),
    #[error("invalid ttl duration: {0}")]
    InvalidTtl(#[from] super::domain::TtlDurationError),
    #[error("invalid catch-up window: {0}")]
    InvalidCatchupWindow(#[from] trogonai_base_proto::convert::DurationConversionError),
    #[error("invalid every duration: {0}")]
    InvalidEvery(#[from] super::domain::EveryDurationError),
    #[error("invalid every starts_at: {0}")]
    InvalidEveryStartsAt(#[from] super::domain::EveryStartsAtError),
    #[error("invalid message headers: {0}")]
    InvalidHeaders(#[from] super::domain::MessageHeadersError),
    #[error("invalid schedule headers: {0}")]
    InvalidScheduleHeaders(#[from] super::domain::ScheduleHeadersError),
    #[error("invalid rrule datetime: {0}")]
    InvalidRRuleDateTime(#[from] super::domain::RRuleDateTimeError),
    #[error("invalid rrule expression: {0}")]
    InvalidRRuleExpression(#[from] super::domain::RRuleExpressionError),
    #[error("invalid timezone: {0}")]
    InvalidTimezone(#[from] super::domain::TimeZoneError),
    #[error("invalid sampling subject: {0}")]
    InvalidSamplingSubject(#[from] super::domain::SamplingSubjectError),
    #[error("invalid timestamp: {0}")]
    InvalidTimestamp(#[from] TimestampConversionError),
    #[error("invalid duration")]
    InvalidDuration(#[from] trogonai_base_proto::convert::StdDurationConversionError),
    #[error("message content is not valid utf-8: {0}")]
    InvalidMessageContentUtf8(#[from] std::str::Utf8Error),
}

fn catchup_window_from_proto(schedule: &wire::Schedule) -> Result<Option<CatchupWindow>, CommandWireError> {
    schedule
        .catchup_window
        .as_option()
        .map(|duration| Ok(CatchupWindow::new(std_from_duration(duration)?)?))
        .transpose()
}

fn schedule_to_proto(
    schedule: &Schedule,
    catchup_window: Option<&CatchupWindow>,
) -> Result<wire::Schedule, EncodeError> {
    let mut wire = v1::Schedule::try_from(&ScheduleEventSchedule::from(schedule))?;
    wire.catchup_window = catchup_window
        .map(|window| duration_from_std(window.as_duration()))
        .transpose()?
        .into();
    Ok(wire)
}

fn schedule_from_proto(schedule: &v1::Schedule) -> Result<Schedule, CommandWireError> {
    let Some(kind) = schedule.kind.as_ref() else {
        return Err(CommandWireError::MissingField("schedule.kind"));
    };

    match kind {
        v1::schedule::Kind::At(at) => {
            let timestamp = at.at.as_option().ok_or(CommandWireError::MissingField("schedule.at"))?;
            Ok(Schedule::At {
                at: datetime_from_timestamp(timestamp)?,
            })
        }
        v1::schedule::Kind::Every(every) => {
            let duration = every
                .every
                .as_option()
                .ok_or(CommandWireError::MissingField("schedule.every"))?;
            let starts_at = every
                .starts_at
                .as_option()
                .map(|timestamp| -> Result<_, CommandWireError> {
                    Ok(EveryStartsAt::new(datetime_from_timestamp(timestamp)?)?)
                })
                .transpose()?;
            Ok(Schedule::Every {
                every: EveryDuration::try_from(std_from_duration(duration)?)?,
                starts_at,
            })
        }
        v1::schedule::Kind::Cron(cron) => {
            Schedule::cron(cron.expr.clone(), timezone_id_from_proto(cron.timezone.as_option()))
                .map_err(CommandWireError::from)
        }
        v1::schedule::Kind::Rrule(rrule) => {
            let dtstart = rrule
                .dtstart
                .as_option()
                .ok_or(CommandWireError::MissingField("schedule.rrule.dtstart"))?;
            let dtstart = datetime_from_timestamp(dtstart)?;
            Ok(Schedule::RRule {
                dtstart: RRuleDateTime::new("dtstart", dtstart.to_rfc3339())?,
                rrule: RRuleExpression::new(rrule.rrule.clone())?,
                timezone: timezone_id_from_proto(rrule.timezone.as_option())
                    .map(RRuleTimezone::new)
                    .transpose()?,
                rdate: rrule
                    .rdate
                    .iter()
                    .map(|timestamp| -> Result<_, CommandWireError> {
                        let value = datetime_from_timestamp(timestamp)?;
                        Ok(RRuleDateTime::new("rdate", value.to_rfc3339())?)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                exdate: rrule
                    .exdate
                    .iter()
                    .map(|timestamp| -> Result<_, CommandWireError> {
                        let value = datetime_from_timestamp(timestamp)?;
                        Ok(RRuleDateTime::new("exdate", value.to_rfc3339())?)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            })
        }
    }
}

fn timezone_id_from_proto(timezone: Option<&trogonai_base_proto::google::r#type::TimeZone>) -> Option<String> {
    timezone.map(|value| value.id.clone()).filter(|id| !id.is_empty())
}

fn delivery_to_proto(delivery: &Delivery) -> Result<wire::Delivery, EncodeError> {
    wire::Delivery::try_from(&ScheduleEventDelivery::from(delivery))
}

fn delivery_from_proto(delivery: &v1::Delivery) -> Result<Delivery, CommandWireError> {
    let Some(v1::delivery::Kind::NatsMessage(message)) = delivery.kind.as_ref() else {
        return Err(CommandWireError::MissingField("delivery.nats_message"));
    };

    let ttl = match message.ttl.as_option() {
        Some(duration) => Some(TtlDuration::try_from(std_from_duration(duration)?)?),
        None => None,
    };
    let source = match message.source.as_option() {
        Some(source) => match source.kind.as_ref() {
            Some(v1::delivery::nats_message::source::Kind::LatestFromSubject(inner)) => {
                Some(SamplingSource::LatestFromSubject {
                    subject: SamplingSubject::new(&inner.subject)?,
                })
            }
            None => return Err(CommandWireError::MissingField("delivery.source.kind")),
        },
        None => None,
    };

    Ok(Delivery::NatsEvent {
        route: DeliveryRoute::new(&message.subject)?,
        ttl,
        source,
    })
}

fn message_to_proto(message: &ScheduleMessage) -> Result<wire::Message, EncodeError> {
    Ok(wire::Message::from(&MessageEnvelope::from(message)))
}

fn message_from_proto(message: &v1::Message) -> Result<ScheduleMessage, CommandWireError> {
    let content = message
        .content
        .as_option()
        .ok_or(CommandWireError::MissingField("message.content"))?;
    let headers = MessageHeaders::new(
        message
            .headers
            .iter()
            .map(|header| (header.name.as_str(), header.value.as_str())),
    )?;

    Ok(ScheduleMessage {
        content: message_content_from_proto(content)?,
        headers: ScheduleHeaders::try_from(headers)?,
    })
}

fn message_content_from_proto(content: &content_v1alpha1::Content) -> Result<MessageContent, CommandWireError> {
    // Domain message content is text; reject non-UTF-8 bytes rather than silently rewriting
    // them with a lossy decode before they become a domain value.
    let data = std::str::from_utf8(&content.data)?;
    if content.content_type == "application/json" {
        Ok(MessageContent::json(data))
    } else {
        Ok(MessageContent::with_content_type(data, content.content_type.clone()))
    }
}

#[cfg(test)]
mod tests;
