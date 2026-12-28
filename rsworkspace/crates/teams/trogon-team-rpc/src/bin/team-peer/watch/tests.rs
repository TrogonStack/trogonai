use super::*;
use buffa::MessageField;
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::peers::v1alpha1 as peer;

fn peer_id() -> String {
    "a".repeat(64)
}

fn presence_at(
    availability: peer::PeerAvailability,
    condition: Option<peer::PeerCondition>,
    delivery: Option<peer::DeliveryCapability>,
    observed: DateTime<Utc>,
    expires: DateTime<Utc>,
) -> peer::PeerPresence {
    peer::PeerPresence {
        peer_id: Some(peer_id()),
        display_name: Some("remy".into()),
        availability: Some(availability.into()),
        condition: condition.map(Into::into),
        delivery_capability: delivery.map(Into::into),
        observed_at: MessageField::some(timestamp_from_datetime(&observed)),
        expires_at: MessageField::some(timestamp_from_datetime(&expires)),
        ..Default::default()
    }
}

fn at(stamp: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(stamp)?.with_timezone(&Utc))
}

#[test]
fn projects_wake_condition_and_availability_without_session_noise() -> Result<()> {
    let now = at("2026-01-01T00:00:00Z")?;
    let (rows, token) = project_page(
        peer::RosterResponse {
            peers: vec![presence_at(
                peer::PeerAvailability::PEER_AVAILABILITY_BLOCKED,
                Some(peer::PeerCondition::PEER_CONDITION_RATE_LIMIT),
                Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE),
                now,
                now + chrono::Duration::seconds(10),
            )],
            next_page_token: Some(peer_id()),
        },
        now,
    )?;
    assert_eq!(token.as_deref(), Some(peer_id().as_str()));
    assert_eq!(rows.len(), 1);
    let document = serde_json::to_value(snapshot(&[rows[0].0.clone()]))?;
    assert_eq!(document["state"], "ok");
    assert_eq!(document["peers"][0]["peer_id"], peer_id());
    assert_eq!(document["peers"][0]["display_name"], "remy");
    assert_eq!(document["peers"][0]["availability"], "blocked");
    assert_eq!(document["peers"][0]["condition"], "rate_limit");
    assert_eq!(document["peers"][0]["delivery_capability"], "autonomous_idle_wake");
    assert_eq!(document["peers"][0].as_object().map(|row| row.len()), Some(5));
    assert!(document.to_string().contains("\"condition\":\"rate_limit\""));
    assert!(!document.to_string().contains("observed_at"));
    assert!(!document.to_string().contains("expires_at"));
    assert!(!document.to_string().contains("session"));
    Ok(())
}

#[test]
fn ignores_renewed_deadlines_and_drops_expired_peers() -> Result<()> {
    let now = at("2026-01-01T00:00:00Z")?;
    let first = project_page(
        peer::RosterResponse {
            peers: vec![presence_at(
                peer::PeerAvailability::PEER_AVAILABILITY_READY,
                None,
                None,
                now,
                now + chrono::Duration::seconds(10),
            )],
            next_page_token: None,
        },
        now,
    )?;
    let renewed = project_page(
        peer::RosterResponse {
            peers: vec![presence_at(
                peer::PeerAvailability::PEER_AVAILABILITY_READY,
                None,
                None,
                now + chrono::Duration::seconds(3),
                now + chrono::Duration::seconds(13),
            )],
            next_page_token: None,
        },
        now + chrono::Duration::seconds(3),
    )?;
    assert_eq!(first.0[0].0, renewed.0[0].0);
    assert_ne!(first.0[0].1, renewed.0[0].1);

    let expired = project_page(
        peer::RosterResponse {
            peers: vec![presence_at(
                peer::PeerAvailability::PEER_AVAILABILITY_READY,
                None,
                None,
                now,
                now + chrono::Duration::seconds(10),
            )],
            next_page_token: None,
        },
        now + chrono::Duration::seconds(10),
    )?;
    assert!(expired.0.is_empty());

    let mut roster = Roster::from([(peer_id(), first.0[0].clone())]);
    let live = current(&mut roster, now);
    assert_eq!(live.len(), 1);
    assert!(current(&mut roster, now + chrono::Duration::seconds(10)).is_empty());
    Ok(())
}

#[test]
fn projects_private_role_worker_delivery_capability() -> Result<()> {
    let now = at("2026-01-01T00:00:00Z")?;
    let (rows, _) = project_page(
        peer::RosterResponse {
            peers: vec![presence_at(
                peer::PeerAvailability::PEER_AVAILABILITY_READY,
                None,
                Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER),
                now,
                now + chrono::Duration::seconds(10),
            )],
            next_page_token: None,
        },
        now,
    )?;
    let document = serde_json::to_value(snapshot(&[rows[0].0.clone()]))?;
    assert_eq!(document["peers"][0]["delivery_capability"], "private_role_worker");
    assert_eq!(document["peers"][0]["availability"], "ready");
    assert!(document["peers"][0]["condition"].is_null());
    Ok(())
}

#[test]
fn fails_closed_on_malformed_presence_and_emits_unavailable_document() -> Result<()> {
    let now = at("2026-01-01T00:00:00Z")?;
    assert!(
        project_page(
            peer::RosterResponse {
                peers: vec![presence_at(
                    peer::PeerAvailability::PEER_AVAILABILITY_READY,
                    Some(peer::PeerCondition::PEER_CONDITION_UNSPECIFIED),
                    None,
                    now,
                    now + chrono::Duration::seconds(10),
                )],
                next_page_token: None,
            },
            now,
        )
        .is_err()
    );
    assert!(
        project_page(
            peer::RosterResponse {
                peers: vec![presence_at(
                    peer::PeerAvailability::PEER_AVAILABILITY_READY,
                    None,
                    Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_UNSPECIFIED),
                    now,
                    now + chrono::Duration::seconds(10),
                )],
                next_page_token: None,
            },
            now,
        )
        .is_err()
    );
    assert!(
        project_page(
            peer::RosterResponse {
                peers: vec![presence_at(
                    peer::PeerAvailability::PEER_AVAILABILITY_READY,
                    None,
                    None,
                    now,
                    now,
                )],
                next_page_token: None,
            },
            now,
        )
        .is_err()
    );
    let document = serde_json::to_value(unavailable())?;
    assert_eq!(document["state"], "unavailable");
    assert_eq!(document["peers"], serde_json::Value::Array(Vec::new()));
    Ok(())
}
