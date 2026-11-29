use std::sync::Arc;

use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};

use super::*;

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("permission")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn amending() -> (Tracer, ApprovalDecision) {
    let tracer = Tracer::disabled();
    let mut state = ApprovalDecision::new();
    assert_eq!(
        state.apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None),
        Event::Redraw
    );
    (tracer, state)
}

fn type_ascii(state: &mut ApprovalDecision, tracer: &Tracer, text: &str) {
    for byte in text.bytes() {
        state.apply(tracer, Action::InsertAscii(byte), AmendmentPolicy::Allowed, None);
    }
}

#[test]
fn moving_the_highlight_and_answering_agree_on_what_is_selected() {
    let tracer = Tracer::disabled();
    let mut state = ApprovalDecision::new();

    assert_eq!(state.selected_answer(), PromptAnswer::Once);
    assert_eq!(
        state.apply(
            &tracer,
            Action::MoveChoice(MenuStep::Previous),
            AmendmentPolicy::Allowed,
            None
        ),
        Event::Redraw
    );
    assert_eq!(state.button(), 2);
    assert_eq!(
        state.apply(&tracer, Action::Submit, AmendmentPolicy::Allowed, None),
        Event::Answered(PromptAnswer::Deny)
    );
    assert_eq!(
        state.apply(&tracer, Action::Number(1), AmendmentPolicy::Allowed, None),
        Event::Answered(PromptAnswer::Always)
    );
    assert_eq!(state.button(), 1);
}

#[test]
fn a_button_that_is_not_there_is_not_pressed() {
    let tracer = Tracer::disabled();
    let mut state = ApprovalDecision::new();

    assert_eq!(
        state.apply(&tracer, Action::Number(3), AmendmentPolicy::Allowed, None),
        Event::Nothing
    );
    assert_eq!(state.button(), 0);

    state.set_offered(OfferedAnswers::WithoutRemembering);
    assert_eq!(
        state.apply(&tracer, Action::Number(2), AmendmentPolicy::Allowed, None),
        Event::Nothing
    );
}

#[test]
fn a_prompt_without_a_remembered_answer_offers_two_buttons() {
    let mut state = ApprovalDecision::new();
    state.set_offered(OfferedAnswers::Every);
    let tracer = Tracer::disabled();
    state.apply(
        &tracer,
        Action::MoveChoice(MenuStep::Previous),
        AmendmentPolicy::Allowed,
        None,
    );
    assert_eq!(state.button(), 2);

    state.set_offered(OfferedAnswers::WithoutRemembering);
    assert_eq!(
        state.button(),
        0,
        "the highlight cannot stand on a button that is no longer drawn"
    );
    assert_eq!(state.selected_answer(), PromptAnswer::Once);
    assert_eq!(
        state.apply(&tracer, Action::Number(1), AmendmentPolicy::Allowed, None),
        Event::Answered(PromptAnswer::Deny),
        "the second of two buttons refuses"
    );
}

#[test]
fn tab_does_nothing_when_nothing_is_being_asked_about() {
    let tracer = Tracer::disabled();
    let mut state = ApprovalDecision::new();

    assert_eq!(
        state.apply(&tracer, Action::Tab, AmendmentPolicy::NoRequest, None),
        Event::Nothing
    );
    assert_eq!(state.button(), 0);
    assert!(!state.is_amending());
}

#[test]
fn tab_moves_the_highlight_when_the_answer_takes_no_note() {
    let tracer = Tracer::disabled();
    let mut state = ApprovalDecision::new();

    assert_eq!(
        state.apply(&tracer, Action::Tab, AmendmentPolicy::Refused, None),
        Event::Redraw
    );
    assert_eq!(state.button(), 1);
    assert!(!state.is_amending());

    assert_eq!(
        state.apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None),
        Event::Redraw,
        "the middle button takes no note whatever the request allows"
    );
    assert_eq!(state.button(), 2);
    assert!(!state.is_amending());
    assert_eq!(
        state.apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None),
        Event::Redraw
    );
    assert!(state.is_amending(), "the refusal does take one");
}

#[test]
fn each_answer_keeps_the_note_typed_for_it_while_the_highlight_moves() {
    let (tracer, mut state) = amending();
    type_ascii(&mut state, &tracer, "y");

    state.apply(
        &tracer,
        Action::MoveChoice(MenuStep::Previous),
        AmendmentPolicy::Allowed,
        None,
    );
    assert_eq!(state.button(), 2);
    assert!(!state.is_amending(), "moving away stops typing");
    state.apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None);
    type_ascii(&mut state, &tracer, "n");

    assert_eq!(state.amendment().draft(AmendedChoice::Allow).text(), "y");
    assert_eq!(state.amendment().draft(AmendedChoice::Deny).text(), "n");
    assert_eq!(state.selected_note(), "n");
    assert_eq!(state.amendment().active_choice(), Some(AmendedChoice::Deny));
}

#[test]
fn a_bounded_note_refuses_the_keystroke_that_would_not_fit() {
    let (tracer, mut state) = amending();

    assert_eq!(
        state.apply(&tracer, Action::InsertAscii(b'a'), AmendmentPolicy::Allowed, Some(1)),
        Event::Redraw
    );
    assert_eq!(
        state.apply(&tracer, Action::InsertAscii(b'b'), AmendmentPolicy::Allowed, Some(1)),
        Event::LimitExceeded
    );
    assert_eq!(state.selected_note(), "a");
}

#[test]
fn a_bounded_paste_goes_in_whole_or_not_at_all() {
    let (_tracer, mut state) = amending();

    assert_eq!(state.insert_note("abc", 4), InsertOutcome::Inserted);
    assert_eq!(state.insert_note("de", 4), InsertOutcome::LimitExceeded);
    assert_eq!(state.selected_note(), "abc");
}

#[test]
fn a_paste_needs_a_note_to_go_into() {
    let mut state = ApprovalDecision::new();

    assert_eq!(state.insert_note("abc", 4), InsertOutcome::Inactive);
    assert_eq!(state.selected_note(), "");
}

#[test]
fn only_printable_ascii_is_typed_by_keystroke() {
    let (tracer, mut state) = amending();

    for byte in [0x1f, 0x7f, 0x80, 0x00] {
        assert_eq!(
            state.apply(&tracer, Action::InsertAscii(byte), AmendmentPolicy::Allowed, None),
            Event::Nothing
        );
    }
    assert_eq!(state.selected_note(), "");
    assert_eq!(
        state.apply(&tracer, Action::InsertAscii(b' '), AmendmentPolicy::Allowed, None),
        Event::Redraw,
        "a space is text somebody typed"
    );
    assert_eq!(state.selected_note(), " ");
}

#[test]
fn a_number_pressed_while_typing_a_note_is_part_of_the_note() {
    let (tracer, mut state) = amending();

    assert_eq!(
        state.apply(&tracer, Action::Number(1), AmendmentPolicy::Allowed, None),
        Event::Redraw
    );
    assert_eq!(state.selected_note(), "2", "the second button is the digit two");
    assert_eq!(state.button(), 0, "the highlight did not move");
}

#[test]
fn editing_a_note_nobody_is_typing_does_nothing() {
    let tracer = Tracer::disabled();
    let mut state = ApprovalDecision::new();

    assert_eq!(
        state.apply(&tracer, Action::Backspace, AmendmentPolicy::Allowed, None),
        Event::Nothing
    );
    assert_eq!(
        state.apply(
            &tracer,
            Action::EditDraft(DraftEdit::Move(CursorMove::WordLeft)),
            AmendmentPolicy::Allowed,
            None
        ),
        Event::Nothing
    );
}

#[test]
fn a_note_is_edited_by_word_and_by_character() {
    let (tracer, mut state) = amending();
    type_ascii(&mut state, &tracer, "alpha beta");

    assert_eq!(
        state.apply(
            &tracer,
            Action::EditDraft(DraftEdit::Delete(Deletion::WordLeft)),
            AmendmentPolicy::Allowed,
            None
        ),
        Event::Redraw
    );
    assert_eq!(state.selected_note(), "alpha ");
    state.apply(&tracer, Action::Backspace, AmendmentPolicy::Allowed, None);
    assert_eq!(state.selected_note(), "alpha");
    state.apply(
        &tracer,
        Action::EditDraft(DraftEdit::Move(CursorMove::Start)),
        AmendmentPolicy::Allowed,
        None,
    );
    state.apply(
        &tracer,
        Action::EditDraft(DraftEdit::Delete(Deletion::WordRight)),
        AmendmentPolicy::Allowed,
        None,
    );
    assert_eq!(state.selected_note(), "");
}

#[test]
fn the_interrupt_refuses_and_reports_the_note_it_threw_away() {
    let (tracer, sink) = traced();
    let mut state = ApprovalDecision::new();
    state.apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None);
    type_ascii(&mut state, &tracer, "x");

    assert_eq!(
        state.apply(&tracer, Action::Deny, AmendmentPolicy::Allowed, None),
        Event::Answered(PromptAnswer::Deny)
    );
    assert!(!state.is_amending());
    assert_eq!(state.selected_note(), "");
    assert!(
        sink.written()
            .contains("approval feedback discarded reason=ctrl_c choice=yes bytes=1"),
        "{}",
        sink.written()
    );
}

#[test]
fn the_answer_carries_the_note_typed_for_it() {
    let (tracer, mut state) = amending();
    type_ascii(&mut state, &tracer, "x");

    let response = state.response(PromptAnswer::Once);
    assert_eq!(response.answer(), PromptAnswer::Once);
    assert_eq!(response.feedback(), Some("x"));
}

#[test]
fn an_answer_with_nothing_typed_carries_no_note() {
    let tracer = Tracer::disabled();
    let mut state = ApprovalDecision::new();
    let event = state.apply(&tracer, Action::Deny, AmendmentPolicy::Allowed, None);

    let Event::Answered(answer) = event else {
        panic!("the interrupt answers: {event:?}");
    };
    let response = state.response(answer);
    assert_eq!(response.answer(), PromptAnswer::Deny);
    assert_eq!(response.feedback(), None);
    assert_eq!(state.button(), 0);
}

#[test]
fn resetting_puts_every_button_and_both_notes_back() {
    let (tracer, sink) = traced();
    let mut state = ApprovalDecision::new();
    state.set_offered(OfferedAnswers::WithoutRemembering);
    state.apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None);
    type_ascii(&mut state, &tracer, "note");

    state.reset(&tracer, "session_reset");

    assert_eq!(state.button(), 0);
    assert_eq!(state.offered(), OfferedAnswers::Every);
    assert!(!state.is_amending());
    assert_eq!(state.selected_note(), "");
    assert!(
        sink.written()
            .contains("approval feedback discarded reason=session_reset choice=yes bytes=4"),
        "{}",
        sink.written()
    );
}

#[test]
fn the_note_that_was_sent_is_not_reported_lost_on_reset() {
    let (tracer, sink) = traced();
    let mut state = ApprovalDecision::new();
    state.apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None);
    type_ascii(&mut state, &tracer, "yes");
    state.apply(
        &tracer,
        Action::MoveChoice(MenuStep::Previous),
        AmendmentPolicy::Allowed,
        None,
    );
    state.apply(&tracer, Action::Tab, AmendmentPolicy::Allowed, None);
    type_ascii(&mut state, &tracer, "no");

    state.reset_after_submission(&tracer);

    let written = sink.written();
    assert!(
        written.contains("approval feedback discarded reason=accepted_submission_unselected choice=yes bytes=3"),
        "{written}"
    );
    assert!(!written.contains("choice=no"), "{written}");
    assert_eq!(state.button(), 0);
}
