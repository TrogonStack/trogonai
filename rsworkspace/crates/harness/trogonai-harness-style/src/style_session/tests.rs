//! Unit tests for the `style_session` module.

use trogonai_harness_output::session_event::{SessionEvent, SessionObserver, TextOrigin};
use trogonai_harness_types::{SessionId, ToolCallId, ToolName, TurnId, TurnPresentationOutcome};

use super::Observed;

fn session() -> SessionId {
    SessionId::new("style-session").expect("fixed session id")
}

fn turn() -> TurnId {
    TurnId::new(1)
}

fn text(observed: &Observed, origin: TextOrigin, text: &str) {
    observed.observe(
        &session(),
        turn(),
        SessionEvent::TextChunk {
            origin,
            text: text.to_owned(),
        },
    );
}

fn tool_started(observed: &Observed) {
    observed.observe(
        &session(),
        turn(),
        SessionEvent::ToolStarted {
            call_id: ToolCallId::new("call-1").expect("fixed call id"),
            tool_name: ToolName::from_static("bash"),
            arguments_json: None,
        },
    );
}

fn finished(observed: &Observed, outcome: TurnPresentationOutcome) {
    observed.observe(&session(), turn(), SessionEvent::TurnFinished { outcome });
}

#[test]
fn the_answer_is_the_text_after_the_last_tool_call() {
    let observed = Observed::default();

    text(&observed, TextOrigin::Assistant, "Let me look.");
    tool_started(&observed);
    text(&observed, TextOrigin::Assistant, "All ");
    text(&observed, TextOrigin::Assistant, "done.");
    finished(&observed, TurnPresentationOutcome::Completed);
    let turn = observed.take();

    assert_eq!(turn.answer, "All done.");
    assert_eq!(turn.failure, None);
}

#[test]
fn notices_are_kept_apart_from_the_answer_in_order() {
    let observed = Observed::default();

    text(&observed, TextOrigin::Operational, "[call 1] first");
    text(&observed, TextOrigin::Assistant, "done");
    text(&observed, TextOrigin::Operational, "[call 2] second");
    let turn = observed.take();

    assert_eq!(turn.answer, "done");
    assert_eq!(turn.notices, ["[call 1] first", "[call 2] second"]);
}

#[test]
fn an_error_is_the_failure_the_turn_ends_with() {
    let observed = Observed::default();

    observed.observe(
        &session(),
        turn(),
        SessionEvent::Error {
            message: "provider refused".to_owned(),
        },
    );
    finished(&observed, TurnPresentationOutcome::Failed);

    assert_eq!(observed.take().failure.as_deref(), Some("provider refused"));
}

#[test]
fn a_new_prompt_starts_from_nothing() {
    let observed = Observed::default();
    text(&observed, TextOrigin::Assistant, "old answer");
    finished(&observed, TurnPresentationOutcome::Interrupted);

    observed.begin();
    let turn = observed.take();

    assert_eq!(turn.answer, "");
    assert!(turn.notices.is_empty());
    assert_eq!(turn.failure, None);
}
