//! Questions that carry the lease's activity and offer a hold, and requests
//! settled by a verdict sent after the decider answered `hold`.

use std::time::Duration;

use trogon_sandbox_contract::{HeldVerdictReply, SecretName};

use super::tests::{Scripted, decide, headers, status_of};
use super::*;
use crate::activity_log::ActivityLog;
use crate::held_requests::{HeldRequests, HoldLimits};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const HOLD: &str = r#"{"verdict":"hold"}"#;

fn holds(limits: HoldLimits) -> Arc<HeldRequests> {
    Arc::new(HeldRequests::new(LeaseId::new("lease-1".to_string()), limits))
}

fn holding(transport: Arc<Scripted>, held: &Arc<HeldRequests>) -> RequestDecider {
    RequestDecider::new(LeaseId::new("lease-1".to_string()), transport, DeciderLimits::default())
        .holding(Arc::clone(held))
}

/// Waits for the decider to be asked `asked` questions, then sends `verdict`
/// for the hold the last one offered.
async fn release_after(
    transport: &Scripted,
    held: &HeldRequests,
    asked: usize,
    verdict: RequestDecideResponse,
) -> Result<HeldVerdictReply, Box<dyn std::error::Error>> {
    loop {
        let seen = transport.seen()?;
        if seen.len() >= asked {
            let ticket = seen[asked - 1].hold.clone().ok_or("the question offered no hold")?;
            return Ok(held.release(&ticket.id, verdict));
        }
        tokio::task::yield_now().await;
    }
}

fn allow() -> RequestDecideResponse {
    RequestDecideResponse::Allow {
        set_headers: BTreeMap::new(),
        remove_headers: Vec::new(),
        cred: None,
        credential: None,
    }
}

#[tokio::test]
async fn the_question_carries_the_lease_activity() -> TestResult {
    let transport = Scripted::new(vec![Ok(r#"{"verdict":"allow"}"#)]);
    let activity = Arc::new(ActivityLog::new());
    let docs = SecretName::new("docs")?;
    activity.requested("docs.example.test", 443, [&docs]);
    let decider = RequestDecider::new(
        LeaseId::new("lease-1".to_string()),
        transport.clone(),
        DeciderLimits::default(),
    )
    .with_activity(activity);
    decide(&decider, &headers(), None).await?;
    let seen = transport.seen()?;
    let summary = seen[0].activity.clone().ok_or("no activity")?;
    assert_eq!(summary.destinations[0].host, "docs.example.test");
    assert_eq!(summary.destinations[0].bindings, vec![docs]);
    assert_eq!(seen[0].hold, None);
    Ok(())
}

#[tokio::test]
async fn a_held_request_goes_through_once_released() -> TestResult {
    let transport = Scripted::new(vec![Ok(HOLD)]);
    let held = holds(HoldLimits::default());
    let decider = holding(transport.clone(), &held);
    let headers = headers();
    let (decision, reply) = tokio::join!(
        decide(&decider, &headers, Some(b"body")),
        release_after(&transport, &held, 1, allow())
    );
    assert_eq!(reply?, HeldVerdictReply::Applied);
    assert_eq!(decision?, RequestDecision::Allow);
    assert_eq!(held.held(), 0);
    Ok(())
}

#[tokio::test]
async fn a_held_request_is_refused_by_a_later_deny() -> TestResult {
    let transport = Scripted::new(vec![Ok(HOLD)]);
    let held = holds(HoldLimits::default());
    let decider = holding(transport.clone(), &held);
    let deny = RequestDecideResponse::Deny {
        status: 403,
        reason: Some("exfiltration".to_string()),
    };
    let headers = headers();
    let (decision, reply) = tokio::join!(
        decide(&decider, &headers, None),
        release_after(&transport, &held, 1, deny)
    );
    assert_eq!(reply?, HeldVerdictReply::Applied);
    assert_eq!(status_of(&decision?)?, (403, "exfiltration".to_string()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_request_whose_verdict_never_comes_is_refused() -> TestResult {
    let transport = Scripted::new(vec![Ok(HOLD)]);
    let held = holds(HoldLimits::new(Duration::from_secs(30), 1, 1024)?);
    let decision = decide(&holding(transport.clone(), &held), &headers(), None).await?;
    assert_eq!(
        status_of(&decision)?,
        (
            503,
            "request decider: the held request was not released in time".to_string()
        )
    );
    assert_eq!(
        transport.seen()?[0].hold.as_ref().map(|t| t.expires_in_ms),
        Some(30_000)
    );
    assert_eq!(held.held(), 0);
    Ok(())
}

#[tokio::test]
async fn a_hold_the_proxy_did_not_offer_is_refused() -> TestResult {
    let transport = Scripted::new(vec![Ok(HOLD)]);
    let decision = decide(&super::tests::decider(transport), &headers(), None).await?;
    assert_eq!(
        status_of(&decision)?,
        (503, "request decider: a hold the proxy did not offer".to_string())
    );
    Ok(())
}

#[tokio::test]
async fn no_hold_is_offered_once_every_hold_is_taken() -> TestResult {
    let transport = Scripted::new(vec![Ok(r#"{"verdict":"allow"}"#)]);
    let held = holds(HoldLimits::new(Duration::from_secs(30), 1, 1024)?);
    let _taken = held.reserve().ok_or("no hold")?;
    decide(&holding(transport.clone(), &held), &headers(), None).await?;
    assert_eq!(transport.seen()?[0].hold, None);
    Ok(())
}

#[tokio::test]
async fn a_held_body_past_the_byte_limit_is_refused() -> TestResult {
    let transport = Scripted::new(vec![Ok(r#"{"verdict":"need_body","max":64}"#), Ok(HOLD)]);
    let held = holds(HoldLimits::new(Duration::from_secs(30), 2, 3)?);
    let decision = decide(&holding(transport.clone(), &held), &headers(), Some(b"four")).await?;
    assert_eq!(
        status_of(&decision)?,
        (503, "request decider: no room left to hold the request".to_string())
    );
    let seen = transport.seen()?;
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].hold, seen[1].hold);
    Ok(())
}
