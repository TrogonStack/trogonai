use super::*;
use crate::constants::NO_REVIEW_REPLY;

fn view<'a>(
    request_id: &'a str,
    handoff_id: &'a str,
    state: &'a str,
    choice: Option<&'a str>,
    expires_at_ms: u64,
) -> SessionInputView<'a> {
    SessionInputView {
        request_id,
        handoff_id,
        revision: if matches!(state, "pending" | "expired") { 1 } else { 2 },
        expires_at_ms,
        state,
        choice,
    }
}

#[test]
fn answered_choices_bind_to_typed_focus() -> Result<()> {
    for (wire, focus) in [
        ("correctness", ReviewFocus::Correctness),
        ("security", ReviewFocus::Security),
        ("performance", ReviewFocus::Performance),
    ] {
        let decision = classify_terminal(
            view("req-1", "msg-1", "answered", Some(wire), 100),
            "msg-1",
            "req-1",
            50,
        )?
        .ok_or_else(|| anyhow!("missing terminal choice"))?;
        assert_eq!(decision, ReviewDecision::Focus(focus, 100));
    }
    Ok(())
}

#[test]
fn decline_and_expiry_skip_without_prompt() -> Result<()> {
    for state in ["declined", "expired"] {
        let decision = classify_terminal(view("req-1", "msg-1", state, None, 100), "msg-1", "req-1", 50)?
            .ok_or_else(|| anyhow!("missing terminal choice"))?;
        assert_eq!(decision, ReviewDecision::Skipped);
    }
    let late = view("req-1", "msg-1", "answered", Some("security"), 50);
    assert_eq!(
        classify_terminal(late, "msg-1", "req-1", 50)?,
        Some(ReviewDecision::Skipped)
    );
    let pending_past = classify_terminal(view("req-1", "msg-1", "pending", None, 40), "msg-1", "req-1", 50)?;
    assert_eq!(pending_past, Some(ReviewDecision::Skipped));
    Ok(())
}

#[test]
fn pending_before_deadline_keeps_waiting() -> Result<()> {
    let pending = classify_terminal(view("req-1", "msg-1", "pending", None, 100), "msg-1", "req-1", 50)?;
    assert_eq!(pending, None);
    Ok(())
}

#[test]
fn fail_closed_on_stale_bad_ids_and_unrecognized_status() {
    assert!(
        classify_terminal(
            view("other", "msg-1", "answered", Some("security"), 100),
            "msg-1",
            "req-1",
            50
        )
        .is_err()
    );
    assert!(
        classify_terminal(
            view("req-1", "other", "answered", Some("security"), 100),
            "msg-1",
            "req-1",
            50
        )
        .is_err()
    );
    assert!(classify_terminal(view("req-1", "msg-1", "answered", None, 100), "msg-1", "req-1", 50).is_err());
    assert!(
        classify_terminal(
            view("req-1", "msg-1", "answered", Some("decline"), 100),
            "msg-1",
            "req-1",
            50
        )
        .is_err()
    );
    assert!(
        classify_terminal(
            view("req-1", "msg-1", "pending", Some("security"), 100),
            "msg-1",
            "req-1",
            50
        )
        .is_err()
    );
    assert!(classify_terminal(view("req-1", "msg-1", "withdrawn", None, 100), "msg-1", "req-1", 50).is_err());
    assert!(classify_terminal(view("req-1", "msg-1", "mystery", None, 100), "msg-1", "req-1", 50).is_err());
    assert!(
        classify_terminal(
            view("req-1", "msg-1", "declined", Some("security"), 100),
            "msg-1",
            "req-1",
            50
        )
        .is_err()
    );
}

#[test]
fn skipped_reply_explains_no_review_ran() {
    assert!(NO_REVIEW_REPLY.contains("No review ran"));
    assert!(NO_REVIEW_REPLY.contains("declined or expired"));
}
