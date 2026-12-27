use chrono::{DateTime, Utc};

use super::*;
use crate::commands::domain::{MessageContent, SamplingSource, ScheduleHeaders, TtlDuration};

fn schedule_id(raw: &str) -> ScheduleId {
    ScheduleId::from_recorded(raw).unwrap()
}

fn at(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw).unwrap().with_timezone(&Utc)
}

fn message() -> ScheduleMessage {
    ScheduleMessage {
        content: MessageContent::json(r#"{"ok":true}"#),
        headers: ScheduleHeaders::default(),
    }
}

fn header_value<'a>(request: &'a ScheduleRequest, name: &str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|header| header.name().as_str() == name)
        .map(|header| header.value().as_str())
}

fn occurrence(delivery: &Delivery, message: &ScheduleMessage) -> Result<DispatchRequest, ScheduleRequestError> {
    DispatchRequest::build_occurrence(
        &schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c05"),
        ScheduleOccurrenceSequence::try_new(1).unwrap(),
        at("2026-01-01T00:00:00Z"),
        delivery,
        message,
    )
}

fn dispatch_header_value<'a>(request: &'a DispatchRequest, name: &str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|header| header.name().as_str() == name)
        .map(|header| header.value().as_str())
}

#[test]
fn wakeup_preserves_subsecond_precision() {
    let request = ScheduleRequest::build_rrule_wakeup(
        &schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c01"),
        at("2026-01-01T00:00:00.123456789Z"),
    )
    .unwrap();

    assert_eq!(
        header_value(&request, "Nats-Schedule"),
        Some("@at 2026-01-01T00:00:00.123456789Z")
    );
}

#[test]
fn wakeup_targets_scheduler_owned_subject_without_a_ttl() {
    let id = schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c1b");
    let request = ScheduleRequest::build_rrule_wakeup(&id, at("2026-06-15T18:00:00Z")).unwrap();
    let key = id.clone();

    assert_eq!(request.subject().as_str(), ScheduleSubject::execution(&key).as_str());
    assert_eq!(
        header_value(&request, "Nats-Schedule"),
        Some("@at 2026-06-15T18:00:00Z")
    );
    assert_eq!(
        header_value(&request, "Nats-Schedule-Target"),
        Some(ScheduleSubject::rrule_wakeup(&key).as_str())
    );
    assert_eq!(header_value(&request, "Nats-Schedule-TTL"), None);
    assert_eq!(header_value(&request, "Content-Type"), Some("application/json"));
    assert_eq!(
        request.payload(),
        format!(r#"{{"schedule_id":"{id}","occurrence_at":"2026-06-15T18:00:00Z"}}"#).as_bytes()
    );
}

#[test]
fn dispatch_request_targets_user_subject_with_user_headers() {
    let message = ScheduleMessage {
        content: MessageContent::json(r#"{"ok":true}"#),
        headers: ScheduleHeaders::new([("x-kind", "0198fa2f6d0a7b1a8cf9f762e73a1c19")]).unwrap(),
    };
    let request = occurrence(&Delivery::nats_event("agent.run").unwrap(), &message).unwrap();

    assert_eq!(request.subject().as_str(), "agent.run");
    assert_eq!(
        dispatch_header_value(&request, "Content-Type"),
        Some("application/json")
    );
    assert_eq!(
        dispatch_header_value(&request, "Trogon-Schedule-Id").map(str::to_owned),
        Some(schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c05").to_string())
    );
    assert_eq!(dispatch_header_value(&request, "Nats-Schedule"), None);
    assert_eq!(dispatch_header_value(&request, "Nats-TTL"), None);
    assert_eq!(
        dispatch_header_value(&request, "x-kind"),
        Some("0198fa2f6d0a7b1a8cf9f762e73a1c19")
    );
    assert_eq!(request.payload(), br#"{"ok":true}"#);
}

#[test]
fn dispatch_ttl_becomes_a_message_ttl_header() {
    let delivery = Delivery::NatsEvent {
        route: DeliveryRoute::new("agent.run").unwrap(),
        ttl: Some(TtlDuration::from_secs(90).unwrap()),
        source: None,
    };
    let request = occurrence(&delivery, &message()).unwrap();

    assert_eq!(dispatch_header_value(&request, "Nats-TTL"), Some("1m30s"));
    assert_eq!(dispatch_header_value(&request, "Nats-Schedule-TTL"), None);
}

#[test]
fn occurrence_dispatch_request_carries_read_model_identity_headers() {
    let request = DispatchRequest::build_occurrence(
        &schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c01"),
        ScheduleOccurrenceSequence::try_new(12).unwrap(),
        at("2026-06-15T18:00:00Z"),
        &Delivery::nats_event("agent.run").unwrap(),
        &message(),
    )
    .unwrap();

    assert_eq!(
        dispatch_header_value(&request, "Trogon-Schedule-Occurrence-Sequence"),
        Some("12")
    );
    assert_eq!(
        dispatch_header_value(&request, "Trogon-Schedule-Occurrence-At"),
        Some("2026-06-15T18:00:00Z")
    );
}

#[test]
fn dispatch_request_rejects_internal_sampling_and_scheduler_owned_headers() {
    let delivery = Delivery::NatsEvent {
        route: DeliveryRoute::new("agent.run").unwrap(),
        ttl: None,
        source: Some(SamplingSource::latest_from_subject("trogon.scheduler.cache").unwrap()),
    };
    let sampling = occurrence(&delivery, &message()).unwrap_err();
    assert!(matches!(
        sampling,
        ScheduleRequestError::SourceIsSchedulerInternal { .. }
    ));

    let message = ScheduleMessage {
        content: MessageContent::json("{}"),
        headers: ScheduleHeaders::new([("Nats-Msg-Id", "value")]).unwrap(),
    };
    let reserved = occurrence(&Delivery::nats_event("agent.run").unwrap(), &message).unwrap_err();
    assert!(matches!(reserved, ScheduleRequestError::ReservedUserHeader { .. }));
}

#[test]
fn nats_reserved_headers_are_detected() {
    for reserved in [
        "Nats-Msg-Id",
        "nats-msg-id",
        "Nats-Schedule",
        "Nats-Schedule-Source",
        "Nats-Schedule-Target",
        "Nats-Schedule-Time-Zone",
        "Nats-Schedule-TTL",
        "Nats-TTL",
    ] {
        assert!(is_reserved_header(reserved), "{reserved}");
    }
}

#[test]
fn reserved_user_headers_are_rejected() {
    for reserved in [
        "Content-Type",
        "content-type",
        "Nats-Msg-Id",
        "Trogon-Schedule-Id",
        "trogon-schedule-extra",
    ] {
        let with_reserved = ScheduleMessage {
            content: MessageContent::json("{}"),
            headers: ScheduleHeaders::new([(reserved, "value")]).unwrap(),
        };
        let error = occurrence(&Delivery::nats_event("agent.run").unwrap(), &with_reserved).unwrap_err();

        assert!(
            matches!(error, ScheduleRequestError::ReservedUserHeader { .. }),
            "{reserved}"
        );
    }
}

#[test]
fn user_headers_are_copied_through_after_the_scheduler_headers() {
    let with_user = ScheduleMessage {
        content: MessageContent::json("{}"),
        headers: ScheduleHeaders::new([("x-kind", "0198fa2f6d0a7b1a8cf9f762e73a1c19")]).unwrap(),
    };
    let request = occurrence(&Delivery::nats_event("agent.run").unwrap(), &with_user).unwrap();

    assert_eq!(
        request.headers().last().map(|header| header.name().as_str()),
        Some("x-kind")
    );
    assert_eq!(
        dispatch_header_value(&request, "x-kind"),
        Some("0198fa2f6d0a7b1a8cf9f762e73a1c19")
    );
}

#[test]
fn delivery_target_inside_a_scheduler_namespace_is_rejected() {
    let id = schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c05");
    let own_subject = ScheduleSubject::execution(&id);
    let other_subject = ScheduleSubject::execution(&schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c1c"));
    let event_subject = ScheduleSubject::event(&id);

    for target in [
        own_subject.as_str(),
        other_subject.as_str(),
        event_subject.as_str(),
        "trogon.scheduler.corrupt-checkpoint",
        "trogon.scheduler.anything",
    ] {
        let error = occurrence(&Delivery::nats_event(target).unwrap(), &message()).unwrap_err();

        assert!(
            matches!(error, ScheduleRequestError::TargetIsSchedulerInternal { .. }),
            "{target}"
        );
    }
}

#[test]
fn delivery_target_outside_scheduler_namespaces_is_accepted() {
    for target in [
        "scheduler.schedules.execution.v2.key",
        "scheduler.other",
        "trogonscheduler.run",
        "agent.run",
    ] {
        assert!(!ScheduleSubject::is_scheduler_internal(target), "{target}");
    }
}

#[test]
fn request_errors_display_and_expose_sources() {
    let unsupported = ScheduleRequestError::SourceIsSchedulerInternal {
        subject: "trogon.scheduler.cache".into(),
    };
    assert_eq!(
        unsupported.to_string(),
        "sampling source 'trogon.scheduler.cache' is inside a scheduler-owned namespace"
    );
    assert!(std::error::Error::source(&unsupported).is_none());

    let go_duration = ScheduleRequestError::GoDuration {
        field: "every",
        source: GoDurationError::TooLarge {
            max_nanos: 1,
            actual_nanos: 2,
        },
    };
    assert_eq!(
        go_duration.to_string(),
        "every duration is invalid: duration of 2ns exceeds the maximum Go duration of 1ns"
    );
    assert!(std::error::Error::source(&go_duration).is_some());

    let reserved = ScheduleRequestError::ReservedUserHeader {
        name: "Content-Type".to_string(),
    };
    assert_eq!(reserved.to_string(), "user header 'Content-Type' is scheduler-owned");
    assert!(std::error::Error::source(&reserved).is_none());

    let target = ScheduleRequestError::TargetIsSchedulerInternal {
        subject: "scheduler.schedules.execution.v1.key".to_string(),
    };
    assert_eq!(
        target.to_string(),
        "delivery target 'scheduler.schedules.execution.v1.key' is inside a scheduler-owned namespace"
    );
    assert!(std::error::Error::source(&target).is_none());
}
