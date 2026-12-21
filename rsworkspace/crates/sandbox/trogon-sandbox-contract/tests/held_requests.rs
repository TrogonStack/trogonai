use std::time::{Duration, UNIX_EPOCH};

use serde_json::json;
use trogon_sandbox_contract::{
    DestinationActivity, HeldVerdictReply, HoldId, HoldIdError, HoldTicket, LeaseActivity, LeaseId,
    MAX_ACTIVITY_DESTINATIONS, RequestDecideRequest, RequestDecideResponse, SecretName,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn destination(host: &str) -> Result<DestinationActivity, Box<dyn std::error::Error>> {
    Ok(DestinationActivity {
        host: host.to_string(),
        port: 443,
        connections: 1,
        requests: 2,
        denied: 0,
        bytes_sent: 300,
        bindings: vec![SecretName::new("github")?],
        last_at: UNIX_EPOCH + Duration::from_secs(1),
    })
}

#[test]
fn a_hold_id_is_one_subject_token() -> TestResult {
    assert_eq!(HoldId::new("h-1_a")?.as_str(), "h-1_a");
    assert_eq!(HoldId::new(""), Err(HoldIdError::Empty));
    assert_eq!(HoldId::new("a.b"), Err(HoldIdError::InvalidCharacter));
    assert_eq!(HoldId::new("a*"), Err(HoldIdError::InvalidCharacter));
    assert_eq!(HoldId::new("a".repeat(65)), Err(HoldIdError::TooLong { max: 64 }));
    assert!(serde_json::from_value::<HoldId>(json!("a>b")).is_err());
    Ok(())
}

#[test]
fn a_question_offers_a_hold_ticket_and_the_lease_activity() -> TestResult {
    let wire = json!({
        "lease_id": "lease-1",
        "method": "POST",
        "host": "uploads.test",
        "port": 443,
        "path": "/",
        "activity": {
            "destinations": [{
                "host": "docs.test",
                "port": 443,
                "connections": 1,
                "requests": 2,
                "bytes_sent": 300,
                "bindings": ["github"],
                "last_at": {"secs_since_epoch": 1, "nanos_since_epoch": 0},
            }],
        },
        "hold": {"id": "h-1", "expires_in_ms": 30000},
    });
    let question: RequestDecideRequest = serde_json::from_value(wire.clone())?;
    assert_eq!(question.lease_id, LeaseId::new("lease-1"));
    assert_eq!(
        question.hold,
        Some(HoldTicket {
            id: HoldId::new("h-1")?,
            expires_in_ms: 30_000,
        })
    );
    assert_eq!(
        question.activity,
        Some(LeaseActivity {
            destinations: vec![destination("docs.test")?],
            omitted: 0,
        })
    );
    assert_eq!(serde_json::to_value(&question)?, wire);
    Ok(())
}

#[test]
fn a_summary_lists_the_most_recent_destinations_and_counts_the_rest() -> TestResult {
    let destinations = (0..MAX_ACTIVITY_DESTINATIONS + 3)
        .map(|n| destination(&format!("d{n}.test")))
        .collect::<Result<Vec<_>, _>>()?;
    let tracked = destinations.len();
    let summary = LeaseActivity::new(destinations, tracked);
    assert_eq!(summary.destinations.len(), MAX_ACTIVITY_DESTINATIONS);
    assert_eq!(summary.destinations[0].host, "d0.test");
    assert_eq!(summary.omitted, 3);
    assert_eq!(serde_json::to_value(LeaseActivity::default())?, json!({}));
    Ok(())
}

#[test]
fn a_decider_can_answer_hold() -> TestResult {
    let hold: RequestDecideResponse = serde_json::from_value(json!({"verdict": "hold"}))?;
    assert_eq!(hold, RequestDecideResponse::Hold {});
    assert_eq!(serde_json::to_value(&hold)?, json!({"verdict": "hold"}));
    assert_eq!(format!("{hold:?}"), "Hold");
    assert!(serde_json::from_value::<RequestDecideResponse>(json!({"verdict": "hold", "id": "x"})).is_err());
    Ok(())
}

#[test]
fn a_held_verdict_reply_says_whether_it_was_applied() -> TestResult {
    assert_eq!(
        serde_json::to_value(HeldVerdictReply::Applied)?,
        json!({"outcome": "applied"})
    );
    assert_eq!(
        serde_json::from_value::<HeldVerdictReply>(json!({"outcome": "unknown"}))?,
        HeldVerdictReply::Unknown
    );
    Ok(())
}
