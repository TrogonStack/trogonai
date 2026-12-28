use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, ElicitationAcceptAction, ElicitationAction, ElicitationContentValue, ElicitationFormMode,
    ElicitationRequestScope, ElicitationSchema, ElicitationSessionScope, ElicitationUrlMode, EnumOption, RequestId,
    StringPropertySchema,
};
use serde_json::{Value, json};

use super::super::review_slot::ReviewSlot;
use super::*;

const SESSION: &str = "session-review";
const NONCE: &str = "nonce-turn-1";

fn focus_property() -> StringPropertySchema {
    StringPropertySchema::new().enum_values(FOCUS_VALUES.map(str::to_owned).to_vec())
}

fn review_schema() -> ElicitationSchema {
    ElicitationSchema::new().property(FOCUS, focus_property(), true)
}

fn review_meta(nonce: &str) -> agent_client_protocol::v1::schema::Meta {
    let mut meta = serde_json::Map::new();
    meta.insert(META_REVIEW_NONCE.to_owned(), Value::String(nonce.to_owned()));
    meta
}

fn valid_request() -> CreateElicitationRequest {
    request_for_nonce(NONCE)
}

fn request_for_nonce(nonce: &str) -> CreateElicitationRequest {
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), review_schema());
    CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(nonce))
}

#[test]
fn accepts_the_closed_review_form() {
    assert!(matches_review(&valid_request(), SESSION, NONCE));
}

#[test]
fn rejects_wrong_message_and_arbitrary_text() {
    let mut request = valid_request();
    request.message = "Pick a focus".into();
    assert!(!matches_review(&request, SESSION, NONCE));
}

#[test]
fn rejects_url_mode() {
    let mode = ElicitationUrlMode::new(
        ElicitationSessionScope::new(SESSION),
        "elicit-1",
        "https://example.test/review",
    );
    let request = CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE));
    assert!(!matches_review(&request, SESSION, NONCE));
}

#[test]
fn rejects_request_scope_without_session() {
    let mode = ElicitationFormMode::new(ElicitationRequestScope::new(RequestId::from(7i64)), review_schema());
    let request = CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE));
    assert!(!matches_review(&request, SESSION, NONCE));
}

#[test]
fn rejects_wrong_or_tool_bound_session() {
    assert!(!matches_review(&valid_request(), "other-session", NONCE));

    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION).tool_call_id("tool-1"),
        review_schema(),
    );
    let request = CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE));
    assert!(!matches_review(&request, SESSION, NONCE));
}

#[test]
fn rejects_missing_wrong_or_extra_meta() {
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), review_schema());
    let bare = CreateElicitationRequest::new(mode.clone(), MESSAGE);
    assert!(!matches_review(&bare, SESSION, NONCE));

    let wrong = CreateElicitationRequest::new(mode.clone(), MESSAGE).meta(review_meta("other-nonce"));
    assert!(!matches_review(&wrong, SESSION, NONCE));

    let mut extra = review_meta(NONCE);
    extra.insert("extra".into(), json!(true));
    let request = CreateElicitationRequest::new(mode, MESSAGE).meta(extra);
    assert!(!matches_review(&request, SESSION, NONCE));
}

#[test]
fn rejects_unknown_properties_and_optional_schema_extras() {
    let with_extra = ElicitationSchema::new()
        .property(FOCUS, focus_property(), true)
        .property("note", StringPropertySchema::new(), false);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), with_extra);
    assert!(!matches_review(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let titled = ElicitationSchema::new()
        .title("Review")
        .property(FOCUS, focus_property(), true);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), titled);
    assert!(!matches_review(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE)),
        SESSION,
        NONCE
    ));
}

#[test]
fn rejects_optional_focus_and_labels_defaults() {
    let optional = ElicitationSchema::new().property(FOCUS, focus_property(), false);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), optional);
    assert!(!matches_review(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let labeled = StringPropertySchema::new()
        .title("Focus")
        .enum_values(FOCUS_VALUES.map(str::to_owned).to_vec());
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(FOCUS, labeled, true),
    );
    assert!(!matches_review(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let with_default = StringPropertySchema::new()
        .enum_values(FOCUS_VALUES.map(str::to_owned).to_vec())
        .default_value("correctness");
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(FOCUS, with_default, true),
    );
    assert!(!matches_review(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let one_of = StringPropertySchema::new().one_of(vec![
        EnumOption::new("correctness", "Correctness"),
        EnumOption::new("security", "Security"),
        EnumOption::new("performance", "Performance"),
    ]);
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(FOCUS, one_of, true),
    );
    assert!(!matches_review(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE)),
        SESSION,
        NONCE
    ));
}

#[test]
fn rejects_alternate_enum_sets() {
    let subset = StringPropertySchema::new().enum_values(vec!["correctness".into(), "security".into()]);
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(FOCUS, subset, true),
    );
    assert!(!matches_review(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let reordered =
        StringPropertySchema::new().enum_values(vec!["security".into(), "correctness".into(), "performance".into()]);
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(FOCUS, reordered, true),
    );
    assert!(!matches_review(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(review_meta(NONCE)),
        SESSION,
        NONCE
    ));
}

#[test]
fn review_answer_accepts_only_the_three_focus_values() -> anyhow::Result<()> {
    for value in FOCUS_VALUES {
        let response = review_answer(Some(value));
        match response.action {
            ElicitationAction::Accept(ElicitationAcceptAction {
                content: Some(content), ..
            }) => {
                assert_eq!(content.len(), 1);
                assert_eq!(
                    content.get(FOCUS),
                    Some(&ElicitationContentValue::String(value.to_owned()))
                );
            }
            _ => anyhow::bail!("expected accepted review choice"),
        }
    }
    Ok(())
}

#[test]
fn review_answer_declines_missing_and_unknown_choices() {
    for choice in [
        None,
        Some(""),
        Some("decline"),
        Some("Correctness"),
        Some("correctness "),
    ] {
        let response = review_answer(choice);
        assert!(
            matches!(response.action, ElicitationAction::Decline),
            "expected decline for {choice:?}"
        );
    }
}

#[tokio::test]
async fn scope_exit_closes_an_unused_window_and_cannot_consume_the_next_turn() -> anyhow::Result<()> {
    let slot = ReviewSlot::default();
    let stale = request_for_nonce(&slot.open().nonce);
    assert!(slot.answer(&stale, SESSION).await.is_err());
    let mut window = slot.open();
    let current = request_for_nonce(&window.nonce);
    assert!(slot.answer(&stale, SESSION).await.is_err());
    assert!(slot.answer(&current, "quinn").await.is_err());
    let operator = async {
        let reply = (&mut window.requested).await?;
        assert!(slot.answer(&current, SESSION).await.is_err());
        reply.send(None).map_err(|_| anyhow::anyhow!("answer receiver closed"))
    };
    let (answer, sent) = tokio::join!(slot.answer(&current, SESSION), operator);
    sent?;
    assert!(matches!(answer?.action, ElicitationAction::Decline));
    Ok(())
}

#[tokio::test]
async fn interrupted_review_cannot_release_a_choice_or_reopen_the_window() -> anyhow::Result<()> {
    let slot = ReviewSlot::default();
    let mut window = slot.open();
    let form = request_for_nonce(&window.nonce);
    let cancel = async {
        drop((&mut window.requested).await?);
        Ok::<_, anyhow::Error>(())
    };
    let (answer, cancelled) = tokio::join!(slot.answer(&form, SESSION), cancel);
    cancelled?;
    assert!(answer.is_err());
    assert!(slot.answer(&form, SESSION).await.is_err());
    Ok(())
}

#[tokio::test]
async fn finishing_before_a_requested_decision_never_returns_the_early_reply() -> anyhow::Result<()> {
    let slot = ReviewSlot::default();
    let mut window = slot.open();
    let request = request_for_nonce(&window.nonce);
    let finish = async {
        let pending = (&mut window.requested).await?;
        let result = window.finish_without_answer(Ok("premature".into()));
        assert!(matches!(
            result
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<super::super::AcpTurnError>()),
            Some(super::super::AcpTurnError::Cancelled)
        ));
        drop(pending);
        Ok::<_, anyhow::Error>(())
    };
    let (reply, closed) = tokio::join!(slot.answer(&request, SESSION), finish);
    closed?;
    assert!(reply.is_err());
    Ok(())
}

#[tokio::test]
async fn finishing_without_a_request_closes_the_form_before_returning_the_reply() -> anyhow::Result<()> {
    let slot = ReviewSlot::default();
    let window = slot.open();
    let request = request_for_nonce(&window.nonce);
    assert_eq!(window.finish_without_answer(Ok("done".into()))?, "done");
    assert!(slot.answer(&request, SESSION).await.is_err());
    Ok(())
}
