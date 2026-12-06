use super::*;
use trogonai_harness_types::history::AssistantHistoryTurn;

fn session_id() -> SessionId {
    SessionId::new("presentation").expect("a session id")
}

fn language() -> ConversationLanguage {
    ConversationLanguage::new("en").expect("a language tag")
}

fn render(history: &[HistoryTurn], usage: SessionTokenUsage) -> String {
    render_session_json(
        &session_id(),
        UnixMillis::new(1),
        UnixMillis::new(2),
        &language(),
        None,
        history,
        usage,
    )
}

#[test]
fn what_a_turn_belongs_to_is_trogonais_business_and_stays_out_of_the_record() {
    let mut user = UserTurn::new("canonical prompt");
    user.work_id = Some(trogonai_harness_types::id::WorkId::new("work-private").expect("a work id"));
    let history = [HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        user,
        "canonical reply",
    )))];

    let json = render(&history, SessionTokenUsage::default());

    assert!(!json.contains("work-private"));
    assert!(!json.contains("work_id"));
    assert!(json.contains("canonical prompt"));
}

#[test]
fn a_session_that_has_spent_nothing_says_nothing_about_spending() {
    let json = render(&[], SessionTokenUsage::default());

    assert!(!json.contains("total_input_tokens"));
    assert!(!json.contains("total_web_search_requests"));
}

#[test]
fn a_count_of_zero_going_out_is_still_worth_recording_beside_one_coming_back() {
    let json = render(
        &[],
        SessionTokenUsage {
            input: 0,
            output: 12,
            web_search_requests: 0,
        },
    );

    assert!(json.contains(r#""total_input_tokens":0,"total_output_tokens":12"#));
    assert!(!json.contains("total_web_search_requests"));
}

#[test]
fn a_session_with_nowhere_to_call_home_is_written_with_an_empty_root() {
    let json = render(&[], SessionTokenUsage::default());

    assert!(json.contains(r#""workspace_root":"""#));
}

#[test]
fn the_record_keeps_the_field_order_a_later_reader_walks() {
    let json = render(&[], SessionTokenUsage::default());

    assert_eq!(
        json,
        concat!(
            r#"{"schema_version":1,"id":"presentation","created_at_ms":1,"updated_at_ms":2,"#,
            r#""workspace_root":"","conversation_language":"en","history_len":0,"history":[]}"#
        )
    );
    assert_eq!(
        json,
        include_str!("../tests/fixtures/session_schema_v1.json").trim_end()
    );
}

#[test]
fn an_image_is_recorded_by_where_it_sits_in_the_session_not_where_it_was_found() {
    let mut user = UserTurn::new("look at this");
    user.images.push(ImageAttachment {
        id: 1,
        path: "/home/someone/secret-project/shot.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("/var/trogonai/sessions/presentation/images/shot.png".to_owned()),
        snapshot_sha256: Some("abc123".to_owned()),
    });
    let history = [HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        user, "seen",
    )))];

    let json = render(&history, SessionTokenUsage::default());

    assert!(json.contains(r#""snapshot_path":"images/shot.png""#));
    assert!(!json.contains("/var/trogonai/sessions"));
}
