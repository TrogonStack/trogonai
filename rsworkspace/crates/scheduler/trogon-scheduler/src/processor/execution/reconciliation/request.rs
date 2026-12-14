use chrono::{DateTime, Utc};

use crate::commands::domain::{
    Delivery, DeliveryRoute, HeaderName, HeaderValue, SamplingSource, SamplingSubject, ScheduleId, ScheduleMessage,
    ScheduleOccurrenceSequence,
};

use super::{GoDurationError, RRuleWakeupPayload, RRuleWakeupPayloadEncodeError, ScheduleSubject, format_go_duration};
use crate::constants::{
    CONTENT_TYPE_HEADER, NATS_RESERVED_HEADERS, NATS_SCHEDULE_HEADER, NATS_SCHEDULE_TARGET_HEADER, NATS_TTL_HEADER,
    TROGON_SCHEDULE_ID_HEADER, TROGON_SCHEDULE_OCCURRENCE_AT_HEADER, TROGON_SCHEDULE_OCCURRENCE_SEQUENCE_HEADER,
    TROGON_SCHEDULE_RESERVED_PREFIX,
};

#[derive(Debug, thiserror::Error)]
pub enum ScheduleRequestError {
    #[error("{field} duration is invalid: {source}")]
    GoDuration {
        field: &'static str,
        #[source]
        source: GoDurationError,
    },
    #[error("user header '{name}' is scheduler-owned")]
    ReservedUserHeader { name: String },
    #[error("delivery target '{subject}' is inside a scheduler-owned namespace")]
    TargetIsSchedulerInternal { subject: String },
    #[error("sampling source '{subject}' is inside a scheduler-owned namespace")]
    SourceIsSchedulerInternal { subject: String },
    #[error("scheduler header '{name}' has a value with characters invalid for NATS headers")]
    InvalidHeaderValue { name: &'static str },
    #[error("scheduler header '{name}' has a name with characters invalid for NATS headers")]
    InvalidHeaderName { name: &'static str },
    #[error("RRULE wakeup payload could not be encoded: {source}")]
    RRuleWakeupPayloadEncode {
        #[source]
        source: RRuleWakeupPayloadEncodeError,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleHeader {
    name: HeaderName,
    value: HeaderValue,
}

impl ScheduleHeader {
    pub fn name(&self) -> &HeaderName {
        &self.name
    }

    pub fn value(&self) -> &HeaderValue {
        &self.value
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleRequest {
    subject: ScheduleSubject,
    headers: Vec<ScheduleHeader>,
    payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRequest {
    subject: DeliveryRoute,
    source: Option<SamplingSource>,
    headers: Vec<ScheduleHeader>,
    payload: Vec<u8>,
}

impl ScheduleRequest {
    pub fn build_rrule_wakeup(schedule_id: &ScheduleId, at: DateTime<Utc>) -> Result<Self, ScheduleRequestError> {
        let subject = ScheduleSubject::execution(schedule_id);
        let target = ScheduleSubject::rrule_wakeup(schedule_id);
        let payload = RRuleWakeupPayload::new(schedule_id.clone(), at)
            .encode()
            .map_err(|source| ScheduleRequestError::RRuleWakeupPayloadEncode { source })?;

        let mut headers = Vec::new();
        push_header(&mut headers, NATS_SCHEDULE_HEADER, at_schedule_value(at))?;
        push_header(&mut headers, NATS_SCHEDULE_TARGET_HEADER, target.as_str().to_string())?;
        push_header(&mut headers, CONTENT_TYPE_HEADER, "application/json")?;
        push_header(&mut headers, TROGON_SCHEDULE_ID_HEADER, schedule_id.to_string())?;

        Ok(Self {
            subject,
            headers,
            payload,
        })
    }

    pub fn subject(&self) -> &ScheduleSubject {
        &self.subject
    }

    pub fn headers(&self) -> &[ScheduleHeader] {
        &self.headers
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

impl DispatchRequest {
    pub(super) fn with_expiry(mut self, expired: bool) -> Result<Self, ScheduleRequestError> {
        if expired {
            push_header(
                &mut self.headers,
                crate::constants::TROGON_SCHEDULE_OCCURRENCE_EXPIRED_HEADER,
                "true",
            )?;
        }
        Ok(self)
    }

    pub fn build_occurrence(
        schedule_id: &ScheduleId,
        occurrence_sequence: ScheduleOccurrenceSequence,
        occurrence_at: DateTime<Utc>,
        delivery: &Delivery,
        message: &ScheduleMessage,
    ) -> Result<Self, ScheduleRequestError> {
        let Delivery::NatsEvent { route, ttl, source } = delivery;
        ensure_delivery_outside_scheduler(delivery)?;

        let mut headers = Vec::new();
        let content_type = message.content.content_type().as_str().to_string();
        push_header(&mut headers, CONTENT_TYPE_HEADER, content_type)?;
        push_header(&mut headers, TROGON_SCHEDULE_ID_HEADER, schedule_id.to_string())?;
        push_header(
            &mut headers,
            TROGON_SCHEDULE_OCCURRENCE_SEQUENCE_HEADER,
            occurrence_sequence.as_u64().to_string(),
        )?;
        push_header(
            &mut headers,
            TROGON_SCHEDULE_OCCURRENCE_AT_HEADER,
            occurrence_at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
        )?;
        if let Some(ttl) = ttl {
            let formatted = format_go_duration(ttl.as_duration())
                .map_err(|source| ScheduleRequestError::GoDuration { field: "ttl", source })?;
            push_header(&mut headers, NATS_TTL_HEADER, formatted)?;
        }
        for header in message.headers.as_slice() {
            let name = header.name().as_str();
            if is_reserved_header(name) {
                return Err(ScheduleRequestError::ReservedUserHeader { name: name.to_string() });
            }
            headers.push(ScheduleHeader {
                name: header.name().clone(),
                value: header.value().clone(),
            });
        }

        Ok(Self {
            subject: route.clone(),
            source: source.clone(),
            headers,
            payload: message.content.as_slice().to_vec(),
        })
    }

    pub fn sampling_subject(&self) -> Option<&SamplingSubject> {
        self.source.as_ref().map(SamplingSource::subject)
    }

    pub fn subject(&self) -> &DeliveryRoute {
        &self.subject
    }

    pub fn headers(&self) -> &[ScheduleHeader] {
        &self.headers
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

pub(super) fn ensure_delivery_outside_scheduler(delivery: &Delivery) -> Result<(), ScheduleRequestError> {
    let Delivery::NatsEvent { route, source, .. } = delivery;
    if let Some(source) = source
        && ScheduleSubject::is_scheduler_internal(source.subject().as_str())
    {
        return Err(ScheduleRequestError::SourceIsSchedulerInternal {
            subject: source.subject().as_str().to_owned(),
        });
    }
    if ScheduleSubject::is_scheduler_internal(route.as_str()) {
        return Err(ScheduleRequestError::TargetIsSchedulerInternal {
            subject: route.as_str().to_string(),
        });
    }
    Ok(())
}

fn at_schedule_value(at: DateTime<Utc>) -> String {
    format!("@at {}", at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
}

/// Header names are static scheduler-owned literals; values can derive from
/// user-supplied data, so value validation failures surface as errors instead
/// of panics.
fn push_header(
    headers: &mut Vec<ScheduleHeader>,
    name: &'static str,
    value: impl Into<String>,
) -> Result<(), ScheduleRequestError> {
    let header_name = HeaderName::new(name).map_err(|_| ScheduleRequestError::InvalidHeaderName { name })?;
    let value = HeaderValue::new(value).map_err(|_| ScheduleRequestError::InvalidHeaderValue { name })?;
    headers.push(ScheduleHeader {
        name: header_name,
        value,
    });
    Ok(())
}

fn is_reserved_header(name: &str) -> bool {
    if NATS_RESERVED_HEADERS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(name))
    {
        return true;
    }
    if CONTENT_TYPE_HEADER.eq_ignore_ascii_case(name) {
        return true;
    }
    matches!(
        name.get(..TROGON_SCHEDULE_RESERVED_PREFIX.len()),
        Some(prefix) if prefix.eq_ignore_ascii_case(TROGON_SCHEDULE_RESERVED_PREFIX)
    )
}

#[cfg(test)]
mod tests;
