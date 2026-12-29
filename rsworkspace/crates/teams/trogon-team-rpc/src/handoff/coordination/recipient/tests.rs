use super::{Congestion, Willingness, grant_covers, willingness_matches};

#[test]
fn willingness_requires_exact_role_and_enough_budget() {
    let ready = Willingness {
        role_id: Some("reviewer"),
        max_budget: Some(5),
    };
    assert!(willingness_matches(ready, "reviewer", 5));
    assert!(willingness_matches(ready, "reviewer", 1));
    assert!(!willingness_matches(ready, "reviewer", 6));
    assert!(!willingness_matches(ready, "author", 1));
    assert!(!willingness_matches(
        Willingness {
            role_id: None,
            max_budget: Some(5),
        },
        "reviewer",
        1
    ));
    assert!(!willingness_matches(
        Willingness {
            role_id: Some("reviewer"),
            max_budget: None,
        },
        "reviewer",
        1
    ));
}

#[test]
fn grant_requires_role_and_every_capability() {
    let roles = ["reviewer".into(), "author".into()];
    let caps = ["verify".into(), "ship".into()];
    assert!(grant_covers(&roles, &caps, "reviewer", &["verify".into()]));
    assert!(grant_covers(
        &roles,
        &caps,
        "reviewer",
        &["verify".into(), "ship".into()]
    ));
    assert!(!grant_covers(&roles, &caps, "ops", &["verify".into()]));
    assert!(!grant_covers(
        &roles,
        &caps,
        "reviewer",
        &["verify".into(), "missing".into()]
    ));
    assert!(grant_covers(&roles, &caps, "author", &[]));
}

#[test]
fn congestion_blocks_any_busy_signal() {
    assert!(
        !Congestion {
            unacknowledged_batch: false,
            pending_inbox: false,
            unsettled_delivery: false,
        }
        .blocks()
    );
    assert!(
        Congestion {
            unacknowledged_batch: true,
            pending_inbox: false,
            unsettled_delivery: false,
        }
        .blocks()
    );
    assert!(
        Congestion {
            unacknowledged_batch: false,
            pending_inbox: true,
            unsettled_delivery: false,
        }
        .blocks()
    );
    assert!(
        Congestion {
            unacknowledged_batch: false,
            pending_inbox: false,
            unsettled_delivery: true,
        }
        .blocks()
    );
}

#[test]
fn private_worker_capacity_tracks_verified_heartbeats_before_selection_and_claim() -> anyhow::Result<()> {
    use super::{Binding, Member, available};
    use trogon_peer::{
        CallerId, CollaborationRef, EnrollmentIdentity, InstallationId, NativeSessionId, PeerHistory,
        PrivateRoleTarget, TenantId, TrustedPeerOwner,
    };
    use trogon_peer_service::MAX_HISTORY_EVENTS;
    use trogonai_proto::{convert::timestamp_from_datetime, peers::v1alpha1 as peer};

    let identity = EnrollmentIdentity::new(
        TrustedPeerOwner::new(TenantId::new("tenant")?, CallerId::new("caller")?),
        InstallationId::new("installation")?,
        NativeSessionId::new("worker")?,
    );
    let id = identity.peer_id().as_str().to_owned();
    let now = chrono::Utc::now();
    let attachment = peer::PeerAttachment {
        attachment_ref: peer::AttachmentRef {
            peer_id: Some(id.clone()),
            connector_id: Some("connector".into()),
            generation: Some(1),
        }
        .into(),
        status: Some(peer::AttachmentStatus::ATTACHMENT_STATUS_ATTACHED.into()),
        observed_at: timestamp_from_datetime(&now).into(),
        expires_at: timestamp_from_datetime(&(now + chrono::Duration::seconds(10))).into(),
    };
    let enrollment = peer::PeerEnrollment {
        peer_id: Some(id),
        tenant_id: Some("tenant".into()),
        caller_id: Some("caller".into()),
        installation_id: Some("installation".into()),
        native_session_id: Some("worker".into()),
        collaboration_ref: Some("checkout".into()),
        display_name: Some("Worker".into()),
        enrolled_at: timestamp_from_datetime(&now).into(),
    };
    let mut history = PeerHistory::initial()
        .evolve(&peer::PeerEvent {
            event: Some(
                peer::PeerEnrolled {
                    enrollment: enrollment.into(),
                }
                .into(),
            ),
        })?
        .evolve(&peer::PeerEvent {
            event: Some(
                peer::PeerAttached {
                    attachment: attachment.clone().into(),
                }
                .into(),
            ),
        })?;
    let heartbeat = peer::PeerEvent {
        event: Some(
            peer::PeerHeartbeatRecorded {
                attachment: attachment.into(),
                availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
                delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
                private_role_id: Some("reviewer".into()),
                private_max_budget: Some(3),
                ..Default::default()
            }
            .into(),
        ),
    };
    while history.event_count() < MAX_HISTORY_EVENTS - 6 {
        history = history.evolve(&heartbeat)?;
    }
    let mut member = Member {
        history,
        pending_delivery: false,
        binding: Binding {
            identity,
            collaboration: CollaborationRef::new("checkout")?,
            team: "checkout".into(),
            agent: "reviewer".into(),
            revision: 1,
        },
    };
    let target = PrivateRoleTarget::try_from(peer::PrivateRoleTarget {
        role_id: Some("reviewer".into()),
        budget: Some(3),
        required_capabilities: vec![],
    })?;
    assert!(available(&member, &target)?);
    member.history = member.history.evolve(&heartbeat)?;
    assert!(!available(&member, &target)?);
    assert!(member.can_claim_private_request());
    member.history = member.history.evolve(&heartbeat)?;
    assert!(!member.can_claim_private_request());
    while member.history.event_count() < MAX_HISTORY_EVENTS {
        member.history = member.history.evolve(&heartbeat)?;
    }
    assert!(!available(&member, &target)?);
    assert!(!member.can_claim_private_request());
    Ok(())
}
