use std::time::Duration;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn held(limits: HoldLimits) -> Arc<HeldRequests> {
    Arc::new(HeldRequests::new(LeaseId::new("lease-1".to_string()), limits))
}

fn deny() -> RequestDecideResponse {
    RequestDecideResponse::Deny {
        status: 403,
        reason: None,
    }
}

#[tokio::test]
async fn a_verdict_reaches_the_request_held_under_its_id() -> TestResult {
    let held = held(HoldLimits::default());
    let hold = held.reserve().ok_or("no hold")?;
    let ticket = hold.ticket();
    assert_eq!(ticket.expires_in_ms, 60_000);
    assert_eq!(held.release(&ticket.id, deny()), HeldVerdictReply::Applied);
    assert_eq!(hold.verdict().await, Some(deny()));
    assert_eq!(held.release(&ticket.id, deny()), HeldVerdictReply::Unknown);
    assert_eq!(held.held(), 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_hold_with_no_verdict_expires() -> TestResult {
    let held = held(HoldLimits::new(Duration::from_secs(5), 1, 0)?);
    let hold = held.reserve().ok_or("no hold")?;
    let id = hold.ticket().id;
    assert_eq!(hold.verdict().await, None);
    assert_eq!(held.held(), 0);
    assert_eq!(held.release(&id, deny()), HeldVerdictReply::Unknown);
    Ok(())
}

#[test]
fn holds_are_bounded_in_number_and_in_bytes() -> TestResult {
    let held = held(HoldLimits::new(Duration::from_secs(5), 2, 100)?);
    let first = held.reserve().ok_or("no first hold")?;
    let second = held.reserve().ok_or("no second hold")?;
    assert!(held.reserve().is_none());
    assert!(first.keep_bytes(60));
    assert!(!second.keep_bytes(41));
    assert!(second.keep_bytes(40));
    assert!(first.keep_bytes(50));
    drop(first);
    assert!(held.reserve().is_some());
    Ok(())
}

#[test]
fn hold_limits_refuse_what_cannot_work() {
    assert_eq!(HoldLimits::new(Duration::ZERO, 1, 0), Err(HoldLimitsError::Timeout));
    assert_eq!(
        HoldLimits::new(MAX_HOLD_TIMEOUT + Duration::from_millis(1), 1, 0),
        Err(HoldLimitsError::Timeout)
    );
    assert_eq!(
        HoldLimits::new(Duration::from_secs(1), 0, 0),
        Err(HoldLimitsError::NoHolds)
    );
}

#[test]
fn a_verdict_that_does_not_parse_refuses_the_request() {
    assert!(parsed(b"{\"verdict\":\"allow\"}").is_some());
    assert_eq!(parsed(b"nonsense"), None);
    assert_eq!(parsed(&vec![b' '; MAX_REPLY_FRAME + 1]), None);
    assert!(matches!(malformed(), RequestDecideResponse::Deny { status: 503, .. }));
}

#[tokio::test]
async fn a_verdict_payload_that_does_not_parse_refuses_the_request() -> TestResult {
    let held = held(HoldLimits::default());
    let hold = held.reserve().ok_or("no hold")?;
    let id = hold.ticket().id;
    assert_eq!(
        held.settle(&id, b"{\"verdict\":\"maybe\"}"),
        HeldVerdictReply::Malformed
    );
    assert_eq!(hold.verdict().await, Some(malformed()));
    assert_eq!(held.settle(&id, b"{\"verdict\":\"allow\"}"), HeldVerdictReply::Unknown);
    Ok(())
}

#[tokio::test]
async fn a_verdict_sent_before_the_hold_is_kept_still_reaches_it() -> TestResult {
    let held = held(HoldLimits::new(Duration::from_secs(5), 1, 0)?);
    let hold = held.reserve().ok_or("no hold")?;
    assert_eq!(held.release(&hold.ticket().id, deny()), HeldVerdictReply::Applied);
    assert!(hold.keep_bytes(10));
    assert_eq!(hold.verdict().await, Some(deny()));
    Ok(())
}
