#![allow(clippy::unwrap_used)]

use buffa::MessageField;
use chrono::{DateTime, TimeZone, Utc};
use trogon_decider::{Decider, testing::TestCase};
use trogon_peer::PeerState;
use trogon_peer::{
    AttachmentRef, CallerId, ConnectorId, EnrollmentIdentity, Heartbeat, HeartbeatError, InstallationId,
    NativeSessionId, PeerId, PeerObservation, PeerObservationError, TenantId, TrustedPeerOwner,
};
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::peers::{state_v1alpha1 as state, v1alpha1 as proto};

fn identity() -> EnrollmentIdentity {
    EnrollmentIdentity::new(
        TrustedPeerOwner::new(TenantId::new("tenant").unwrap(), CallerId::new("caller").unwrap()),
        InstallationId::new("installation").unwrap(),
        NativeSessionId::new("session").unwrap(),
    )
}

fn attachment(
    identity: &EnrollmentIdentity,
    connector: &str,
    generation: u64,
    now: DateTime<Utc>,
) -> proto::PeerAttachment {
    proto::PeerAttachment {
        attachment_ref: MessageField::some(proto::AttachmentRef {
            peer_id: Some(identity.peer_id().to_string()),
            connector_id: Some(connector.to_owned()),
            generation: Some(generation),
        }),
        status: Some(proto::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED.into()),
        observed_at: MessageField::some(timestamp_from_datetime(&now)),
        expires_at: MessageField::some(timestamp_from_datetime(&(now + chrono::Duration::seconds(10)))),
    }
}

fn state(now: DateTime<Utc>) -> PeerState {
    let identity = identity();
    state::PeerState {
        enrollment: MessageField::some(proto::PeerEnrollment {
            peer_id: Some(identity.peer_id().to_string()),
            tenant_id: Some("tenant".to_owned()),
            caller_id: Some("caller".to_owned()),
            installation_id: Some("installation".to_owned()),
            native_session_id: Some("session".to_owned()),
            collaboration_ref: Some("collaboration".to_owned()),
            display_name: Some("Peer".to_owned()),
            enrolled_at: MessageField::some(timestamp_from_datetime(&now)),
        }),
        attachment: MessageField::some(attachment(&identity, "old_connector", 1, now)),
        availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
        next_intake_ordinal: Some(19),
        inbox: vec![proto::InboxEntry::default()],
        outbox: vec![proto::OutboxEntry::default()],
        batches: vec![proto::PeerBatch::default()],
        dispositions: vec![proto::RecipientReceipt::default()],
        ..Default::default()
    }
    .into()
}

fn reference(connector: &str, generation: u64) -> AttachmentRef {
    AttachmentRef::new(
        PeerId::parse(identity().peer_id().to_string()).unwrap(),
        ConnectorId::new(connector).unwrap(),
        generation,
    )
    .unwrap()
}
fn heartbeat(connector: &str, generation: u64, now: DateTime<Utc>, active_at: Option<DateTime<Utc>>) -> Heartbeat {
    heartbeat_with_capability(connector, generation, now, active_at, None)
}

fn heartbeat_with_capability(
    connector: &str,
    generation: u64,
    now: DateTime<Utc>,
    active_at: Option<DateTime<Utc>>,
    delivery_capability: Option<proto::DeliveryCapability>,
) -> Heartbeat {
    Heartbeat::new(
        identity().owner().clone(),
        reference(connector, generation),
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_BUSY,
            None,
            active_at,
            delivery_capability,
        )
        .unwrap(),
        now,
    )
}

fn prompt_only() -> Option<buffa::EnumValue<proto::DeliveryCapability>> {
    Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_ON_USER_PROMPT.into())
}

fn idle_wake() -> Option<buffa::EnumValue<proto::DeliveryCapability>> {
    Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into())
}

fn private_role_worker() -> Option<buffa::EnumValue<proto::DeliveryCapability>> {
    Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into())
}

#[test]
fn heartbeat_renews_only_connectivity_without_fabricating_progress() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let before = state(start);
    let renewed = attachment(&identity(), "old_connector", 1, now);
    let event = proto::PeerEvent {
        event: Some(
            proto::PeerHeartbeatRecorded {
                attachment: MessageField::some(renewed.clone()),
                availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                delivery_capability: prompt_only(),
                ..Default::default()
            }
            .into(),
        ),
    };
    let mut expected = before.clone();
    expected.attachment = MessageField::some(renewed);
    expected.delivery_capability = prompt_only();
    let command = heartbeat("old_connector", 1, now, None);
    assert_eq!(command.owner(), identity().owner());
    assert_eq!(command.attachment(), &reference("old_connector", 1));
    assert_eq!(command.stream_id(), identity().peer_id());
    assert_eq!(
        command.observation().availability(),
        proto::PeerAvailability::PEER_AVAILABILITY_BUSY
    );
    assert_eq!(command.observation().condition(), None);
    assert_eq!(command.observation().active_at(), None);
    assert_eq!(command.now(), now);
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(command)
        .then([event])
        .then_state(expected);
}

#[test]
fn heartbeat_cannot_revive_an_expired_or_replaced_connector() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    TestCase::<Heartbeat>::new()
        .given_state(state(start))
        .when(heartbeat(
            "old_connector",
            1,
            start + chrono::Duration::seconds(10),
            None,
        ))
        .then_error(HeartbeatError::Expired);
    for (connector, generation) in [("old_connector", 2), ("other", 1)] {
        TestCase::<Heartbeat>::new()
            .given_state(state(start))
            .when(heartbeat(
                connector,
                generation,
                start + chrono::Duration::seconds(2),
                None,
            ))
            .then_error(HeartbeatError::Fenced);
    }
}

#[test]
fn heartbeat_rejects_clock_and_activity_regression() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    TestCase::<Heartbeat>::new()
        .given_state(state(start))
        .when(heartbeat(
            "old_connector",
            1,
            start - chrono::Duration::seconds(1),
            None,
        ))
        .then_error(HeartbeatError::ClockRegression);
    let now = start + chrono::Duration::seconds(2);
    TestCase::<Heartbeat>::new()
        .given_state(state(start))
        .when(heartbeat(
            "old_connector",
            1,
            now,
            Some(now + chrono::Duration::seconds(1)),
        ))
        .then_error(HeartbeatError::InvalidActivity);
    let mut before = state(start);
    before.active_at = MessageField::some(timestamp_from_datetime(&start));
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(heartbeat(
            "old_connector",
            1,
            now,
            Some(start - chrono::Duration::seconds(1)),
        ))
        .then_error(HeartbeatError::InvalidActivity);
}

#[test]
fn heartbeat_rejects_a_different_authenticated_owner() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let command = Heartbeat::new(
        TrustedPeerOwner::new(TenantId::new("tenant").unwrap(), CallerId::new("other").unwrap()),
        reference("old_connector", 1),
        PeerObservation::new(proto::PeerAvailability::PEER_AVAILABILITY_READY, None, None, None).unwrap(),
        start + chrono::Duration::seconds(1),
    );
    TestCase::<Heartbeat>::new()
        .given_state(state(start))
        .when(command)
        .then_error(HeartbeatError::OwnerMismatch);
}

#[test]
fn peer_reference_and_observation_reject_invalid_boundary_values() {
    for raw in [
        "".to_owned(),
        "a".repeat(63),
        "a".repeat(65),
        "A".repeat(64),
        "g".repeat(64),
    ] {
        assert!(PeerId::parse(raw).is_err());
    }
    assert!(
        AttachmentRef::new(
            PeerId::parse(identity().peer_id().to_string()).unwrap(),
            ConnectorId::new("connector").unwrap(),
            0
        )
        .is_err()
    );
    for outside in [
        DateTime::<Utc>::from_timestamp(-62_135_596_801, 0).unwrap(),
        DateTime::<Utc>::from_timestamp(253_402_300_800, 0).unwrap(),
        DateTime::<Utc>::from_timestamp(59, 1_000_000_000).unwrap(),
    ] {
        assert!(matches!(
            PeerObservation::new(
                proto::PeerAvailability::PEER_AVAILABILITY_READY,
                None,
                Some(outside),
                None
            ),
            Err(PeerObservationError::InvalidActivity)
        ));
    }
    assert!(PeerObservation::new(proto::PeerAvailability::PEER_AVAILABILITY_UNSPECIFIED, None, None, None).is_err());
    assert!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_BLOCKED,
            Some(proto::PeerCondition::PEER_CONDITION_UNSPECIFIED),
            None,
            None
        )
        .is_err()
    );
    assert!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_READY,
            None,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_UNSPECIFIED)
        )
        .is_err()
    );
}

#[test]
fn heartbeat_preserves_reported_activity_across_connectivity_only_renewals() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let mut before = state(start);
    before.active_at = MessageField::some(timestamp_from_datetime(&start));
    let renewed = attachment(&identity(), "old_connector", 1, now);
    let event = proto::PeerEvent {
        event: Some(
            proto::PeerHeartbeatRecorded {
                attachment: MessageField::some(renewed.clone()),
                availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                active_at: before.active_at.clone(),
                delivery_capability: prompt_only(),
                ..Default::default()
            }
            .into(),
        ),
    };
    let mut expected = before.clone();
    expected.attachment = MessageField::some(renewed);
    expected.delivery_capability = prompt_only();
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(heartbeat("old_connector", 1, now, None))
        .then([event])
        .then_state(expected);
}

#[test]
fn heartbeat_replay_rejects_unknown_observations_or_loss_of_progress() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let mut before = state(start);
    before.active_at = MessageField::some(timestamp_from_datetime(&start));
    for mutation in 0..4 {
        let mut recorded = proto::PeerHeartbeatRecorded {
            attachment: MessageField::some(attachment(&identity(), "old_connector", 1, now)),
            availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
            active_at: before.active_at.clone(),
            delivery_capability: prompt_only(),
            ..Default::default()
        };
        match mutation {
            0 => recorded.availability = Some(buffa::EnumValue::from(91)),
            1 => recorded.condition = Some(buffa::EnumValue::from(91)),
            2 => recorded.active_at = MessageField::default(),
            _ => recorded.delivery_capability = Some(buffa::EnumValue::from(91)),
        }
        assert!(
            trogon_peer::commands::state::evolve(
                before.clone(),
                &proto::PeerEvent {
                    event: Some(recorded.into())
                }
            )
            .is_err()
        );
    }
}

#[test]
fn a_heartbeat_requires_enrollment_history_before_it_can_renew_a_lease() {
    let now = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    TestCase::<Heartbeat>::new()
        .given_no_history()
        .when(heartbeat("old_connector", 1, now, None))
        .then_error(HeartbeatError::MissingEnrollment);
}

#[test]
fn heartbeat_replay_cannot_replace_a_fence_or_accept_a_renewal_after_expiry() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    for (connector, generation, seconds) in [
        ("old_connector", 2, 2),
        ("other_connector", 1, 2),
        ("old_connector", 1, 10),
    ] {
        let event = proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(attachment(
                        &identity(),
                        connector,
                        generation,
                        start + chrono::Duration::seconds(seconds),
                    )),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    ..Default::default()
                }
                .into(),
            ),
        };
        assert!(matches!(
            trogon_peer::commands::state::evolve(state(start), &event),
            Err(trogon_peer::EvolveError::InvalidAttachment)
        ));
    }
}

#[test]
fn heartbeat_binding_exposes_the_same_owner_and_attachment_that_guard_the_write() {
    let now = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let command = heartbeat("old_connector", 1, now, Some(now));
    assert_eq!(command.owner(), identity().owner());
    assert_eq!(command.attachment(), &reference("old_connector", 1));
    assert_eq!(command.stream_id(), command.attachment().peer_id());
    assert_eq!(command.now(), now);
    assert_eq!(command.observation().active_at(), Some(now));
    assert_eq!(
        command.observation().availability(),
        proto::PeerAvailability::PEER_AVAILABILITY_BUSY
    );
    TestCase::<Heartbeat>::new()
        .given_no_history()
        .when(command)
        .then_error(HeartbeatError::MissingEnrollment);
}

#[test]
fn heartbeat_replay_cannot_renew_at_the_expiry_boundary_or_change_generation() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    for (generation, seconds) in [(2, 1), (1, 10)] {
        let event = proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(attachment(
                        &identity(),
                        "old_connector",
                        generation,
                        start + chrono::Duration::seconds(seconds),
                    )),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_READY.into()),
                    ..Default::default()
                }
                .into(),
            ),
        };
        assert_eq!(
            trogon_peer::commands::state::evolve(state(start), &event),
            Err(trogon_peer::EvolveError::InvalidAttachment)
        );
    }
}

#[test]
fn observation_rejects_activity_outside_the_wire_timestamp_range() {
    for at in [DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC] {
        assert!(matches!(
            PeerObservation::new(proto::PeerAvailability::PEER_AVAILABILITY_READY, None, Some(at), None),
            Err(trogon_peer::PeerObservationError::InvalidActivity)
        ));
    }
}

#[test]
fn heartbeat_cannot_renew_a_valid_detached_attachment_even_with_the_matching_fence() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let mut before = state(start);
    let detached = before.attachment.as_option_mut().unwrap();
    detached.status = Some(proto::AttachmentStatus::ATTACHMENT_STATUS_DETACHED.into());
    detached.observed_at = MessageField::some(timestamp_from_datetime(&now));
    detached.expires_at = detached.observed_at.clone();
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(heartbeat("old_connector", 1, now, None))
        .then_error(HeartbeatError::Inactive);
}

#[test]
fn heartbeat_rejects_a_leap_clock_before_serializing_attachment_observation() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 59).unwrap();
    let leap = Utc.timestamp_opt(start.timestamp(), 1_500_000_000).single().unwrap();
    TestCase::<Heartbeat>::new()
        .given_state(state(start))
        .when(heartbeat("old_connector", 1, leap, None))
        .then_error(HeartbeatError::InvalidState(trogon_peer::EvolveError::TimestampRange {
            field: "attachment.observed_at",
        }));
    TestCase::<Heartbeat>::new()
        .given_state(state(start))
        .when(heartbeat(
            "old_connector",
            1,
            start + chrono::Duration::seconds(2),
            None,
        ))
        .then(vec![proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(attachment(
                        &identity(),
                        "old_connector",
                        1,
                        start + chrono::Duration::seconds(2),
                    )),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    delivery_capability: prompt_only(),
                    ..Default::default()
                }
                .into(),
            ),
        }]);
}

#[test]
fn old_connectors_default_to_prompt_only_delivery_capability() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let before = state(start);
    let renewed = attachment(&identity(), "old_connector", 1, now);
    let mut expected = before.clone();
    expected.attachment = MessageField::some(renewed.clone());
    expected.delivery_capability = prompt_only();
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(heartbeat("old_connector", 1, now, None))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    delivery_capability: prompt_only(),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(expected);
}

#[test]
fn idle_wake_heartbeat_advertises_and_preserves_capability_across_renewals() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let before = state(start);
    let renewed = attachment(&identity(), "old_connector", 1, now);
    let mut after_advertise = before.clone();
    after_advertise.attachment = MessageField::some(renewed.clone());
    after_advertise.delivery_capability = idle_wake();
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(heartbeat_with_capability(
            "old_connector",
            1,
            now,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE),
        ))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    delivery_capability: idle_wake(),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(after_advertise.clone());

    let later = now + chrono::Duration::seconds(2);
    let renewed_again = attachment(&identity(), "old_connector", 1, later);
    let mut expected = after_advertise.clone();
    expected.attachment = MessageField::some(renewed_again.clone());
    TestCase::<Heartbeat>::new()
        .given_state(after_advertise)
        .when(heartbeat("old_connector", 1, later, None))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed_again),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    delivery_capability: idle_wake(),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(expected);
}

#[test]
fn private_role_worker_heartbeat_selects_a_distinct_capability() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let before = state(start);
    let renewed = attachment(&identity(), "old_connector", 1, now);
    let mut after_advertise = before.clone();
    after_advertise.attachment = MessageField::some(renewed.clone());
    after_advertise.delivery_capability = private_role_worker();
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(heartbeat_with_capability(
            "old_connector",
            1,
            now,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        ))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    delivery_capability: private_role_worker(),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(after_advertise.clone());

    let later = now + chrono::Duration::seconds(2);
    let renewed_again = attachment(&identity(), "old_connector", 1, later);
    let mut expected = after_advertise.clone();
    expected.attachment = MessageField::some(renewed_again.clone());
    TestCase::<Heartbeat>::new()
        .given_state(after_advertise)
        .when(heartbeat("old_connector", 1, later, None))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed_again),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    delivery_capability: private_role_worker(),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(expected);
}

#[test]
fn omitted_capability_on_the_same_attachment_does_not_elevate_prompt_only() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let mut before = state(start);
    before.delivery_capability = prompt_only();
    let renewed = attachment(&identity(), "old_connector", 1, now);
    let mut expected = before.clone();
    expected.attachment = MessageField::some(renewed.clone());
    expected.delivery_capability = prompt_only();
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(heartbeat("old_connector", 1, now, None))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    delivery_capability: prompt_only(),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(expected);
}

#[test]
fn heartbeat_replay_rejects_unspecified_or_unknown_delivery_capability() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let before = state(start);
    for capability in [
        Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_UNSPECIFIED.into()),
        Some(buffa::EnumValue::from(91)),
    ] {
        let recorded = proto::PeerHeartbeatRecorded {
            attachment: MessageField::some(attachment(&identity(), "old_connector", 1, now)),
            availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
            delivery_capability: capability,
            ..Default::default()
        };
        assert!(
            trogon_peer::commands::state::evolve(
                before.clone(),
                &proto::PeerEvent {
                    event: Some(recorded.into())
                }
            )
            .is_err()
        );
    }
}

fn ready_private_role(role: Option<&str>, budget: Option<u64>) -> PeerObservation {
    PeerObservation::new(
        proto::PeerAvailability::PEER_AVAILABILITY_READY,
        None,
        None,
        Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
    )
    .unwrap()
    .with_private_role(role.map(str::to_owned), budget)
    .unwrap()
}

fn heartbeat_ready_private_role(
    connector: &str,
    generation: u64,
    now: DateTime<Utc>,
    role: Option<&str>,
    budget: Option<u64>,
) -> Heartbeat {
    Heartbeat::new(
        identity().owner().clone(),
        reference(connector, generation),
        ready_private_role(role, budget),
        now,
    )
}

#[test]
fn private_role_willingness_requires_a_paired_ready_private_worker() {
    assert!(matches!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_READY,
            None,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        )
        .unwrap()
        .with_private_role(Some("builder".into()), None),
        Err(PeerObservationError::UnpairedPrivateRole)
    ));
    assert!(matches!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_READY,
            None,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        )
        .unwrap()
        .with_private_role(None, Some(3)),
        Err(PeerObservationError::UnpairedPrivateRole)
    ));
    assert!(matches!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_READY,
            None,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE),
        )
        .unwrap()
        .with_private_role(Some("builder".into()), Some(3)),
        Err(PeerObservationError::PrivateRoleRequiresCapability)
    ));
    assert!(matches!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_BUSY,
            None,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        )
        .unwrap()
        .with_private_role(Some("builder".into()), Some(3)),
        Err(PeerObservationError::PrivateRoleRequiresReady)
    ));
    assert!(matches!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_BLOCKED,
            Some(proto::PeerCondition::PEER_CONDITION_AUTHENTICATION),
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        )
        .unwrap()
        .with_private_role(Some("builder".into()), Some(3)),
        Err(PeerObservationError::PrivateRoleRequiresReady)
    ));
    assert!(matches!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_READY,
            Some(proto::PeerCondition::PEER_CONDITION_APPROVAL),
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        )
        .unwrap()
        .with_private_role(Some("builder".into()), Some(3)),
        Err(PeerObservationError::PrivateRoleForbidsCondition)
    ));
    assert!(matches!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_READY,
            None,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        )
        .unwrap()
        .with_private_role(Some("builder".into()), Some(0)),
        Err(PeerObservationError::InvalidPrivateBudget)
    ));
    for role in ["", "   ", "  builder  ", "role\nline", &"r".repeat(129)] {
        assert!(matches!(
            PeerObservation::new(
                proto::PeerAvailability::PEER_AVAILABILITY_READY,
                None,
                None,
                Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
            )
            .unwrap()
            .with_private_role(Some(role.into()), Some(3)),
            Err(PeerObservationError::InvalidPrivateRole(_))
        ));
    }
    let ready = PeerObservation::new(
        proto::PeerAvailability::PEER_AVAILABILITY_READY,
        None,
        None,
        Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
    )
    .unwrap()
    .with_private_role(Some("builder".into()), Some(3))
    .unwrap();
    assert_eq!(ready.private_role_id(), Some("builder"));
    assert_eq!(ready.private_max_budget(), Some(3));
}

#[test]
fn ready_private_worker_heartbeat_records_and_clears_willingness() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let before = state(start);
    let renewed = attachment(&identity(), "old_connector", 1, now);
    let mut with_willingness = before.clone();
    with_willingness.attachment = MessageField::some(renewed.clone());
    with_willingness.availability = Some(proto::PeerAvailability::PEER_AVAILABILITY_READY.into());
    with_willingness.delivery_capability = private_role_worker();
    with_willingness.private_role_id = Some("builder".into());
    with_willingness.private_max_budget = Some(3);
    TestCase::<Heartbeat>::new()
        .given_state(before)
        .when(heartbeat_ready_private_role(
            "old_connector",
            1,
            now,
            Some("builder"),
            Some(3),
        ))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_READY.into()),
                    delivery_capability: private_role_worker(),
                    private_role_id: Some("builder".into()),
                    private_max_budget: Some(3),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(with_willingness.clone());

    let later = now + chrono::Duration::seconds(2);
    let renewed_again = attachment(&identity(), "old_connector", 1, later);
    let mut cleared = with_willingness.clone();
    cleared.attachment = MessageField::some(renewed_again.clone());
    cleared.private_role_id = None;
    cleared.private_max_budget = None;
    TestCase::<Heartbeat>::new()
        .given_state(with_willingness)
        .when(heartbeat_ready_private_role("old_connector", 1, later, None, None))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed_again),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_READY.into()),
                    delivery_capability: private_role_worker(),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(cleared);
}

#[test]
fn switching_to_busy_clears_willingness_and_rejects_a_busy_pair() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let mut before = state(start);
    before.availability = Some(proto::PeerAvailability::PEER_AVAILABILITY_READY.into());
    before.delivery_capability = private_role_worker();
    before.private_role_id = Some("builder".into());
    before.private_max_budget = Some(3);
    let renewed = attachment(&identity(), "old_connector", 1, now);
    let mut expected = before.clone();
    expected.attachment = MessageField::some(renewed.clone());
    expected.availability = Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into());
    expected.private_role_id = None;
    expected.private_max_budget = None;
    TestCase::<Heartbeat>::new()
        .given_state(before.clone())
        .when(heartbeat_with_capability(
            "old_connector",
            1,
            now,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        ))
        .then([proto::PeerEvent {
            event: Some(
                proto::PeerHeartbeatRecorded {
                    attachment: MessageField::some(renewed),
                    availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                    delivery_capability: private_role_worker(),
                    ..Default::default()
                }
                .into(),
            ),
        }])
        .then_state(expected);

    assert!(matches!(
        PeerObservation::new(
            proto::PeerAvailability::PEER_AVAILABILITY_BUSY,
            None,
            None,
            Some(proto::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
        )
        .unwrap()
        .with_private_role(Some("builder".into()), Some(3)),
        Err(PeerObservationError::PrivateRoleRequiresReady)
    ));
}

#[test]
fn heartbeat_replay_accepts_legacy_absence_and_rejects_malformed_willingness() {
    let start = Utc.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap();
    let now = start + chrono::Duration::seconds(2);
    let before = state(start);
    let legacy = proto::PeerEvent {
        event: Some(
            proto::PeerHeartbeatRecorded {
                attachment: MessageField::some(attachment(&identity(), "old_connector", 1, now)),
                availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
                delivery_capability: prompt_only(),
                ..Default::default()
            }
            .into(),
        ),
    };
    let mut expected = before.clone();
    expected.attachment = MessageField::some(attachment(&identity(), "old_connector", 1, now));
    expected.delivery_capability = prompt_only();
    assert_eq!(
        trogon_peer::commands::state::evolve(before.clone(), &legacy),
        Ok(expected)
    );

    for mutation in 0..6 {
        let mut recorded = proto::PeerHeartbeatRecorded {
            attachment: MessageField::some(attachment(&identity(), "old_connector", 1, now)),
            availability: Some(proto::PeerAvailability::PEER_AVAILABILITY_READY.into()),
            delivery_capability: private_role_worker(),
            private_role_id: Some("builder".into()),
            private_max_budget: Some(3),
            ..Default::default()
        };
        match mutation {
            0 => recorded.private_max_budget = None,
            1 => recorded.private_role_id = None,
            2 => recorded.private_max_budget = Some(0),
            3 => recorded.private_role_id = Some("role\nline".into()),
            4 => {
                recorded.availability = Some(proto::PeerAvailability::PEER_AVAILABILITY_BUSY.into());
            }
            _ => {
                recorded.condition = Some(proto::PeerCondition::PEER_CONDITION_APPROVAL.into());
            }
        }
        assert!(
            trogon_peer::commands::state::evolve(
                before.clone(),
                &proto::PeerEvent {
                    event: Some(recorded.into())
                }
            )
            .is_err()
        );
    }
}
