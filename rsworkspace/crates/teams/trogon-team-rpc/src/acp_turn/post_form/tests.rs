use agent_client_protocol::v1::schema::{
    CreateElicitationRequest, ElicitationAcceptAction, ElicitationAction, ElicitationContentValue, ElicitationFormMode,
    ElicitationRequestScope, ElicitationSchema, ElicitationSessionScope, ElicitationUrlMode, EnumOption, RequestId,
    StringPropertySchema,
};
use serde_json::{Value, json};

use super::super::form_slot::PostSlot;
use super::super::review_form::matches_review;
use super::*;

const SESSION: &str = "session-post";
const NONCE: &str = "nonce-post-1";

fn status_property() -> StringPropertySchema {
    StringPropertySchema::new().enum_values(POST_VALUES.map(str::to_owned).to_vec())
}

fn post_schema() -> ElicitationSchema {
    ElicitationSchema::new().property(STATUS, status_property(), true)
}

fn post_meta(nonce: &str) -> agent_client_protocol::v1::schema::Meta {
    let mut meta = serde_json::Map::new();
    meta.insert(META_POST_NONCE.to_owned(), Value::String(nonce.to_owned()));
    meta
}

fn valid_request() -> CreateElicitationRequest {
    request_for_nonce(NONCE)
}

fn request_for_nonce(nonce: &str) -> CreateElicitationRequest {
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), post_schema());
    CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(nonce))
}

#[test]
fn accepts_the_closed_post_form() {
    assert!(matches_post(&valid_request(), SESSION, NONCE));
}

#[test]
fn rejects_wrong_message_and_arbitrary_text() {
    let mut request = valid_request();
    request.message = "Post now".into();
    assert!(!matches_post(&request, SESSION, NONCE));
}

#[test]
fn rejects_url_mode() {
    let mode = ElicitationUrlMode::new(
        ElicitationSessionScope::new(SESSION),
        "elicit-1",
        "https://example.test/post",
    );
    let request = CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE));
    assert!(!matches_post(&request, SESSION, NONCE));
}

#[test]
fn rejects_request_scope_without_session() {
    let mode = ElicitationFormMode::new(ElicitationRequestScope::new(RequestId::from(7i64)), post_schema());
    let request = CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE));
    assert!(!matches_post(&request, SESSION, NONCE));
}

#[test]
fn rejects_wrong_or_tool_bound_session() {
    assert!(!matches_post(&valid_request(), "other-session", NONCE));

    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION).tool_call_id("tool-1"),
        post_schema(),
    );
    let request = CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE));
    assert!(!matches_post(&request, SESSION, NONCE));
}

#[test]
fn rejects_missing_wrong_or_extra_meta() {
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), post_schema());
    let bare = CreateElicitationRequest::new(mode.clone(), MESSAGE);
    assert!(!matches_post(&bare, SESSION, NONCE));

    let wrong = CreateElicitationRequest::new(mode.clone(), MESSAGE).meta(post_meta("other-nonce"));
    assert!(!matches_post(&wrong, SESSION, NONCE));

    let mut extra = post_meta(NONCE);
    extra.insert("extra".into(), json!(true));
    let request = CreateElicitationRequest::new(mode, MESSAGE).meta(extra);
    assert!(!matches_post(&request, SESSION, NONCE));
}

#[test]
fn rejects_review_nonce_and_operation_metadata() {
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), post_schema());
    let mut review_meta = serde_json::Map::new();
    review_meta.insert(
        super::super::constants::META_REVIEW_NONCE.to_owned(),
        Value::String(NONCE.to_owned()),
    );
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode.clone(), MESSAGE).meta(review_meta),
        SESSION,
        NONCE
    ));

    let mut with_ids = post_meta(NONCE);
    with_ids.insert("operation_id".into(), json!("op-1"));
    with_ids.insert("message_id".into(), json!("msg-1"));
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(with_ids),
        SESSION,
        NONCE
    ));
}

#[test]
fn rejects_unknown_properties_and_optional_schema_extras() {
    let with_extra = ElicitationSchema::new()
        .property(STATUS, status_property(), true)
        .property("note", StringPropertySchema::new(), false);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), with_extra);
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let titled = ElicitationSchema::new()
        .title("Post")
        .property(STATUS, status_property(), true);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), titled);
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE)),
        SESSION,
        NONCE
    ));
}

#[test]
fn rejects_optional_status_and_labels_defaults() {
    let optional = ElicitationSchema::new().property(STATUS, status_property(), false);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), optional);
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let labeled = StringPropertySchema::new()
        .title("Status")
        .enum_values(POST_VALUES.map(str::to_owned).to_vec());
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(STATUS, labeled, true),
    );
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let with_default = StringPropertySchema::new()
        .enum_values(POST_VALUES.map(str::to_owned).to_vec())
        .default_value("posted");
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(STATUS, with_default, true),
    );
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let one_of = StringPropertySchema::new().one_of(vec![EnumOption::new("posted", "Posted")]);
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(STATUS, one_of, true),
    );
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE)),
        SESSION,
        NONCE
    ));
}

#[test]
fn rejects_alternate_enum_sets() {
    let empty = StringPropertySchema::new().enum_values(Vec::<String>::new());
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(STATUS, empty, true),
    );
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE)),
        SESSION,
        NONCE
    ));

    let expanded = StringPropertySchema::new().enum_values(vec!["posted".into(), "failed".into()]);
    let mode = ElicitationFormMode::new(
        ElicitationSessionScope::new(SESSION),
        ElicitationSchema::new().property(STATUS, expanded, true),
    );
    assert!(!matches_post(
        &CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE)),
        SESSION,
        NONCE
    ));
}

#[test]
fn never_matches_the_review_form() {
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), post_schema());
    let post = CreateElicitationRequest::new(mode, MESSAGE).meta(post_meta(NONCE));
    assert!(!matches_review(&post, SESSION, NONCE));

    let focus =
        StringPropertySchema::new().enum_values(super::super::constants::FOCUS_VALUES.map(str::to_owned).to_vec());
    let review_schema = ElicitationSchema::new().property(super::super::constants::REVIEW_FIELD, focus, true);
    let mode = ElicitationFormMode::new(ElicitationSessionScope::new(SESSION), review_schema);
    let mut review_meta = serde_json::Map::new();
    review_meta.insert(
        super::super::constants::META_REVIEW_NONCE.to_owned(),
        Value::String(NONCE.to_owned()),
    );
    let review = CreateElicitationRequest::new(mode, super::super::constants::REVIEW_MESSAGE).meta(review_meta);
    assert!(matches_review(&review, SESSION, NONCE));
    assert!(!matches_post(&review, SESSION, NONCE));
}

#[test]
fn post_answer_accepts_only_confirmed_success() -> anyhow::Result<()> {
    let response = post_answer(true);
    match response.action {
        ElicitationAction::Accept(ElicitationAcceptAction {
            content: Some(content), ..
        }) => {
            assert_eq!(content.len(), 1);
            assert_eq!(
                content.get(STATUS),
                Some(&ElicitationContentValue::String("posted".to_owned()))
            );
        }
        _ => anyhow::bail!("expected accepted post status"),
    }
    assert!(matches!(post_answer(false).action, ElicitationAction::Cancel));
    Ok(())
}

#[tokio::test]
async fn scope_exit_closes_an_unused_window_and_cannot_consume_the_next_turn() -> anyhow::Result<()> {
    let slot = PostSlot::default();
    let stale = request_for_nonce(&slot.open().nonce);
    assert!(slot.answer(&stale, SESSION).await.is_err());
    let mut window = slot.open();
    let current = request_for_nonce(&window.nonce);
    assert!(slot.answer(&stale, SESSION).await.is_err());
    assert!(slot.answer(&current, "quinn").await.is_err());
    let operator = async {
        let reply = (&mut window.requested).await?;
        assert!(slot.answer(&current, SESSION).await.is_err());
        reply.send(false).map_err(|_| anyhow::anyhow!("answer receiver closed"))
    };
    let (answer, sent) = tokio::join!(slot.answer(&current, SESSION), operator);
    sent?;
    assert!(matches!(answer?.action, ElicitationAction::Cancel));
    Ok(())
}

#[tokio::test]
async fn duplicate_claim_after_success_cannot_repost() -> anyhow::Result<()> {
    let slot = PostSlot::default();
    let mut window = slot.open();
    let form = request_for_nonce(&window.nonce);
    let operator = async {
        let reply = (&mut window.requested).await?;
        reply.send(true).map_err(|_| anyhow::anyhow!("answer receiver closed"))
    };
    let (answer, sent) = tokio::join!(slot.answer(&form, SESSION), operator);
    sent?;
    assert!(matches!(
        answer?.action,
        ElicitationAction::Accept(ElicitationAcceptAction { .. })
    ));
    assert!(slot.answer(&form, SESSION).await.is_err());
    Ok(())
}

#[tokio::test]
async fn interrupted_post_cannot_release_success_or_reopen_the_window() -> anyhow::Result<()> {
    let slot = PostSlot::default();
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
async fn finishing_before_a_requested_post_never_returns_the_early_reply() -> anyhow::Result<()> {
    let slot = PostSlot::default();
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
    let slot = PostSlot::default();
    let window = slot.open();
    let request = request_for_nonce(&window.nonce);
    assert_eq!(window.finish_without_answer(Ok("done".into()))?, "done");
    assert!(slot.answer(&request, SESSION).await.is_err());
    Ok(())
}
