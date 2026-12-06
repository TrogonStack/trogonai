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

fn text_of(amendment: &Amendment, choice: AmendedChoice) -> &str {
    amendment.draft(choice).text()
}

#[test]
fn each_answer_keeps_its_own_note() {
    let (tracer, _sink) = traced();
    let mut amendment = Amendment::new();

    amendment.begin(AmendedChoice::Allow);
    assert_eq!(amendment.insert("re"), InsertOutcome::Inserted);
    amendment.begin(AmendedChoice::Deny);
    assert_eq!(amendment.insert("no"), InsertOutcome::Inserted);

    assert_eq!(text_of(&amendment, AmendedChoice::Allow), "re");
    assert_eq!(text_of(&amendment, AmendedChoice::Deny), "no");

    amendment.discard(&tracer, "test");
    assert_eq!(amendment.active_choice(), None);
    assert!(text_of(&amendment, AmendedChoice::Allow).is_empty());
    assert!(text_of(&amendment, AmendedChoice::Deny).is_empty());
}

#[test]
fn nothing_is_typed_until_an_answer_is_chosen() {
    let mut amendment = Amendment::new();

    assert_eq!(amendment.insert("x"), InsertOutcome::Inactive);
    assert_eq!(amendment.insert_within("x", 8), InsertOutcome::Inactive);
    assert!(!amendment.delete(Deletion::Backward));
    assert!(!amendment.move_cursor(CursorMove::Left));
    assert!(!amendment.is_active());
    assert_eq!(amendment.active_draft(), None);
    assert!(text_of(&amendment, AmendedChoice::Allow).is_empty());
    assert!(text_of(&amendment, AmendedChoice::Deny).is_empty());
}

#[test]
fn only_the_answers_that_take_a_note_have_one() {
    assert_eq!(AmendedChoice::for_button(0), Some(AmendedChoice::Allow));
    assert_eq!(
        AmendedChoice::for_button(1),
        None,
        "remembering an answer stores a rule, which has nowhere to put prose"
    );
    assert_eq!(AmendedChoice::for_button(2), Some(AmendedChoice::Deny));
    assert_eq!(AmendedChoice::for_button(3), None);
    assert_eq!(AmendedChoice::Allow.to_string(), "yes");
    assert_eq!(AmendedChoice::Deny.to_string(), "no");
}

#[test]
fn both_answers_are_edited_the_same_way() {
    for choice in AmendedChoice::ALL {
        let mut amendment = Amendment::new();
        amendment.begin(choice);

        amendment.insert("ac");
        amendment.move_cursor(CursorMove::Left);
        amendment.insert("b");
        amendment.move_cursor(CursorMove::Right);
        amendment.delete(Deletion::Backward);
        for _ in 0..3 {
            amendment.move_cursor(CursorMove::Left);
        }
        amendment.delete(Deletion::Backward);
        amendment.move_cursor(CursorMove::Right);

        assert_eq!(text_of(&amendment, choice), "ab");
        assert_eq!(amendment.draft(choice).cursor(), 1);
        let other = if choice == AmendedChoice::Allow {
            AmendedChoice::Deny
        } else {
            AmendedChoice::Allow
        };
        assert!(text_of(&amendment, other).is_empty());
    }
}

#[test]
fn a_note_is_edited_by_drawn_characters_and_by_words() {
    let mut amendment = Amendment::new();
    amendment.begin(AmendedChoice::Deny);
    amendment.insert("alpha beta 👨‍👩‍👧‍👦");

    amendment.move_cursor(CursorMove::WordLeft);
    assert_eq!(amendment.draft(AmendedChoice::Deny).cursor(), 11);
    assert!(amendment.delete(Deletion::Forward));
    assert_eq!(
        text_of(&amendment, AmendedChoice::Deny),
        "alpha beta ",
        "a family is one character to delete, not seven"
    );

    amendment.move_cursor(CursorMove::Start);
    assert_eq!(amendment.draft(AmendedChoice::Deny).cursor(), 0);
    amendment.move_cursor(CursorMove::WordRight);
    assert_eq!(amendment.draft(AmendedChoice::Deny).cursor(), 5);
    amendment.move_cursor(CursorMove::End);
    assert_eq!(amendment.draft(AmendedChoice::Deny).cursor(), 11);
}

#[test]
fn a_ceiling_refuses_the_whole_insert_and_keeps_the_note() {
    let mut amendment = Amendment::new();
    amendment.begin(AmendedChoice::Allow);

    assert_eq!(amendment.insert_within("abc", 4), InsertOutcome::Inserted);
    assert_eq!(amendment.insert_within("de", 4), InsertOutcome::LimitExceeded);
    assert_eq!(text_of(&amendment, AmendedChoice::Allow), "abc");
    assert_eq!(
        amendment.insert_within("", 2),
        InsertOutcome::Inserted,
        "typing nothing is not typing too much, even past the ceiling"
    );
    assert_eq!(amendment.insert_within("d", 4), InsertOutcome::Inserted);
    assert_eq!(text_of(&amendment, AmendedChoice::Allow), "abcd");
}

#[test]
fn moving_between_answers_leaves_both_notes_where_they_were() {
    let mut amendment = Amendment::new();
    amendment.begin(AmendedChoice::Deny);
    amendment.insert("because");
    amendment.clear_active();

    assert!(!amendment.is_active());
    assert_eq!(amendment.insert("more"), InsertOutcome::Inactive);
    assert_eq!(text_of(&amendment, AmendedChoice::Deny), "because");

    amendment.begin(AmendedChoice::Deny);
    assert_eq!(amendment.insert(" so"), InsertOutcome::Inserted);
    assert_eq!(text_of(&amendment, AmendedChoice::Deny), "because so");
}

#[test]
fn discarding_a_typed_note_says_where_it_went() {
    let (tracer, sink) = traced();
    let mut amendment = Amendment::new();
    amendment.begin(AmendedChoice::Allow);
    amendment.insert("y");
    amendment.begin(AmendedChoice::Deny);
    amendment.insert("n");

    amendment.discard(&tracer, "cancelled");

    let written = sink.written();
    assert!(
        written.contains("approval feedback discarded reason=cancelled choice=yes bytes=1"),
        "{written}"
    );
    assert!(
        written.contains("approval feedback discarded reason=cancelled choice=no bytes=1"),
        "{written}"
    );
}

#[test]
fn discarding_a_note_nobody_typed_says_nothing() {
    let (tracer, sink) = traced();
    let mut amendment = Amendment::new();
    amendment.begin(AmendedChoice::Allow);

    amendment.discard(&tracer, "cancelled");

    assert!(sink.written().is_empty());
}

#[test]
fn the_note_that_was_sent_is_not_reported_lost() {
    let (tracer, sink) = traced();
    let mut amendment = Amendment::new();
    amendment.begin(AmendedChoice::Allow);
    amendment.insert("yes please");
    amendment.begin(AmendedChoice::Deny);
    amendment.insert("n");

    amendment.discard_after_submission(&tracer, Some(AmendedChoice::Allow));

    let written = sink.written();
    assert!(
        written.contains("approval feedback discarded reason=accepted_submission_unselected choice=no bytes=1"),
        "{written}"
    );
    assert!(
        !written.contains("choice=yes"),
        "the note that was delivered was not lost: {written}"
    );
    assert!(text_of(&amendment, AmendedChoice::Allow).is_empty());
    assert!(text_of(&amendment, AmendedChoice::Deny).is_empty());
    assert_eq!(amendment.active_choice(), None);
}

#[test]
fn an_answer_that_takes_no_note_loses_both_of_them() {
    let (tracer, sink) = traced();
    let mut amendment = Amendment::new();
    amendment.begin(AmendedChoice::Allow);
    amendment.insert("y");
    amendment.begin(AmendedChoice::Deny);
    amendment.insert("n");

    amendment.discard_after_submission(&tracer, None);

    let written = sink.written();
    assert!(written.contains("choice=yes bytes=1"), "{written}");
    assert!(written.contains("choice=no bytes=1"), "{written}");
}

#[test]
fn a_note_is_only_traced_on_the_permission_scope() {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("session")))
        .with_sink(sink.clone());
    let mut amendment = Amendment::new();
    amendment.begin(AmendedChoice::Deny);
    amendment.insert("n");

    amendment.discard(&tracer, "cancelled");

    assert!(sink.written().is_empty());
}
