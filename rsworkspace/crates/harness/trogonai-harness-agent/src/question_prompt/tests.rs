use std::sync::Arc;

use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_types::question::QuestionOption;

use super::*;

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("input")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn quiet() -> Tracer {
    Tracer::disabled()
}

fn typed(scalar: char) -> Action {
    Action::Insert(TypedCharacter::new(scalar).expect("a printable character"))
}

fn type_text(prompt: &mut QuestionPrompt, text: &str) {
    for scalar in text.chars() {
        prompt.apply(typed(scalar));
    }
}

fn sample(prompt: &mut QuestionPrompt) {
    prompt.sync(
        &quiet(),
        &[QuestionBatchEntry::new(
            "Should we proceed?",
            vec![
                QuestionOption::new("Yes").described("go ahead"),
                QuestionOption::new("No"),
                QuestionOption::new("Maybe").described("decide later"),
            ],
        )],
        FreeformSlot::Offered,
    );
}

fn batch(prompt: &mut QuestionPrompt, questions: &[&str], labels: &[&str]) {
    let options: Vec<QuestionOption> = labels.iter().map(|l| QuestionOption::new(*l)).collect();
    let entries: Vec<QuestionBatchEntry> = questions
        .iter()
        .map(|question| QuestionBatchEntry::new(*question, options.clone()))
        .collect();
    prompt.sync(&quiet(), &entries, FreeformSlot::Offered);
}

fn choice_index(prompt: &QuestionPrompt) -> usize {
    prompt.entries[prompt.current_index].choice_index
}

fn draft_of(prompt: &QuestionPrompt, index: usize) -> &str {
    prompt.entries[index].draft.text()
}

fn cursor_of(prompt: &QuestionPrompt, index: usize) -> usize {
    prompt.entries[index].draft.cursor()
}

fn answer_of(prompt: &QuestionPrompt, index: usize) -> Option<&str> {
    prompt.entries[index].answer.as_ref().map(Answer::text)
}

#[test]
fn every_question_pairs_with_what_it_was_answered_with() {
    let mut prompt = QuestionPrompt::new();
    batch(&mut prompt, &["First?", "Second?"], &["Alpha", "Beta"]);

    assert_eq!(
        prompt.question_answers(),
        vec![QuestionAnswer::new("First?", ""), QuestionAnswer::new("Second?", ""),]
    );

    prompt.apply(Action::SelectOrdinal(1));
    prompt.apply(Action::SelectOrdinal(0));

    assert_eq!(
        prompt.question_answers(),
        vec![
            QuestionAnswer::new("First?", "Beta"),
            QuestionAnswer::new("Second?", "Alpha"),
        ]
    );
}

#[test]
fn a_typed_choice_and_a_typed_answer_both_land() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    assert_eq!(
        prompt.apply(Action::MoveChoice(ChoiceDirection::Previous)),
        Event::Redraw
    );
    assert!(prompt.is_freeform_selected());
    assert_eq!(prompt.apply(typed('a')), Event::Redraw);
    assert_eq!(prompt.apply(typed('b')), Event::Redraw);
    assert_eq!(
        prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Left))),
        Event::Redraw
    );
    assert_eq!(
        prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::Forward))),
        Event::Redraw
    );
    assert_eq!(draft_of(&prompt, 0), "a");

    assert_eq!(
        prompt.apply(Action::MoveChoice(ChoiceDirection::Previous)),
        Event::Redraw
    );
    assert!(!prompt.is_freeform_selected());
    assert_eq!(
        prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Start))),
        Event::Nothing
    );
}

#[test]
fn the_projection_shows_the_entry_being_answered_and_nothing_when_there_is_none() {
    let mut prompt = QuestionPrompt::new();
    assert!(prompt.projection().is_none());

    let options = vec![
        QuestionOption::new("Yes").described("Continue."),
        QuestionOption::new("No"),
    ];
    prompt.sync(
        &quiet(),
        &[
            QuestionBatchEntry::new("First?", options.clone()),
            QuestionBatchEntry::new("Second?", options),
        ],
        FreeformSlot::Offered,
    );

    let projection = prompt.projection().expect("a prompt is up");
    assert_eq!(projection.index, 0);
    assert_eq!(projection.count, 2);
    let entry = projection.current.expect("a question is being answered");
    assert_eq!(entry.question, "First?");
    assert_eq!(entry.choices.len(), 3);
    assert_eq!(entry.choices[0].description(), Some("Continue."));
    assert!(!projection.is_freeform_selected());

    prompt.move_choice(ChoiceDirection::Previous);
    let freeform = prompt.projection().expect("a prompt is up");
    assert!(freeform.is_freeform_selected());
    assert_eq!(freeform.current.expect("a question").choices[2].label(), FREEFORM_LABEL);

    prompt.discard(&quiet(), "test_cleanup");
    assert!(prompt.projection().is_none());
}

#[test]
fn the_next_entry_action_cycles_without_answering_anything() {
    let mut prompt = QuestionPrompt::new();
    batch(&mut prompt, &["Q0?", "Q1?", "Q2?"], &["One", "Two"]);

    for expected in [1, 2, 0] {
        assert_eq!(prompt.apply(Action::NextEntry), Event::Redraw);
        assert_eq!(prompt.current_index, expected);
    }
    assert_eq!(prompt.answers(), None);
}

#[test]
fn walking_away_from_an_entry_leaves_its_draft_and_its_answer_alone() {
    let mut prompt = QuestionPrompt::new();
    batch(&mut prompt, &["Q0?", "Q1?"], &["One", "Two"]);

    prompt.apply(Action::Submit);
    assert_eq!(prompt.current_index, 1);
    prompt.apply(Action::NextEntry);
    assert_eq!(prompt.current_index, 0);
    prompt.move_choice(ChoiceDirection::Next);
    assert_eq!(choice_index(&prompt), 1);
    assert_eq!(answer_of(&prompt, 0), Some("One"));

    prompt.apply(Action::NextEntry);
    prompt.apply(Action::NextEntry);
    assert_eq!(prompt.current_index, 0);
    assert_eq!(choice_index(&prompt), 1);
    assert_eq!(answer_of(&prompt, 0), Some("One"));
}

#[test]
fn answering_out_of_order_moves_on_to_whichever_entry_is_still_open() {
    let mut prompt = QuestionPrompt::new();
    batch(&mut prompt, &["Q0?", "Q1?", "Q2?"], &["One", "Two"]);

    prompt.apply(Action::NextEntry);
    prompt.apply(Action::NextEntry);
    assert_eq!(prompt.apply(Action::Submit), Event::Answered(2));
    assert_eq!(prompt.current_index, 0);
    assert_eq!(answer_of(&prompt, 0), None);
    assert_eq!(answer_of(&prompt, 1), None);
    assert_eq!(answer_of(&prompt, 2), Some("One"));

    assert_eq!(prompt.apply(Action::Submit), Event::Answered(0));
    assert_eq!(prompt.current_index, 1);
    assert_eq!(prompt.apply(Action::Submit), Event::AllDecided);
    assert_eq!(prompt.answers(), Some(vec!["One", "One", "One"]));
}

#[test]
fn a_revisited_entry_still_holds_the_draft_and_the_answer_it_was_left_with() {
    let mut prompt = QuestionPrompt::new();
    batch(&mut prompt, &["Q0?", "Q1?"], &["One"]);

    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "saved");
    prompt.apply(Action::Submit);
    prompt.apply(Action::NextEntry);
    assert_eq!(prompt.current_index, 0);

    prompt.apply(typed('x'));
    assert_eq!(draft_of(&prompt, 0), "savedx");
    prompt.apply(Action::NextEntry);
    prompt.apply(Action::NextEntry);

    assert!(prompt.is_freeform_selected());
    assert_eq!(draft_of(&prompt, 0), "savedx");
    assert_eq!(answer_of(&prompt, 0), Some("saved"));
}

#[test]
fn typing_does_nothing_while_a_choice_the_model_offered_is_highlighted() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    assert!(prompt.is_active());
    for scalar in "typing a reply hjkl".chars() {
        assert_eq!(prompt.apply(typed(scalar)), Event::Nothing);
        assert_eq!(choice_index(&prompt), 0);
        assert_eq!(answer_of(&prompt, 0), None);
    }
}

#[test]
fn an_ordinal_past_the_last_choice_selects_nothing() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    assert_eq!(prompt.apply(Action::SelectOrdinal(9)), Event::Nothing);
    assert_eq!(prompt.apply(Action::SelectOrdinal(4)), Event::Nothing);
    assert_eq!(choice_index(&prompt), 0);
    assert_eq!(answer_of(&prompt, 0), None);

    assert_eq!(prompt.apply(Action::SelectOrdinal(1)), Event::AllDecided);
    assert_eq!(prompt.entries[0].choice_index, 1);
    assert_eq!(answer_of(&prompt, 0), Some("No"));
}

#[test]
fn the_ordinal_past_the_models_last_choice_is_the_freeform_slot() {
    let mut prompt = QuestionPrompt::new();
    batch(
        &mut prompt,
        &["Choose?"],
        &["One", "Two", "Three", "Four", "Five", "Six"],
    );

    assert_eq!(prompt.apply(Action::SelectOrdinal(6)), Event::Redraw);
    assert_eq!(choice_index(&prompt), 6);
    assert!(prompt.is_freeform_selected());

    prompt.move_choice(ChoiceDirection::Next);
    assert_eq!(choice_index(&prompt), 0);
    for scalar in "890".chars() {
        assert_eq!(prompt.apply(typed(scalar)), Event::Nothing);
        assert_eq!(choice_index(&prompt), 0);
    }
}

#[test]
fn an_ordinal_answers_the_entry_being_looked_at_and_not_another() {
    let mut prompt = QuestionPrompt::new();
    prompt.sync(
        &quiet(),
        &[
            QuestionBatchEntry::new("First?", vec![QuestionOption::new("A1"), QuestionOption::new("A2")]),
            QuestionBatchEntry::new("Second?", vec![QuestionOption::new("B1"), QuestionOption::new("B2")]),
        ],
        FreeformSlot::Offered,
    );

    assert_eq!(prompt.apply(Action::SelectOrdinal(1)), Event::Answered(0));
    assert_eq!(answer_of(&prompt, 0), Some("A2"));
    assert_eq!(prompt.current_index, 1);
    assert_eq!(choice_index(&prompt), 0);
    assert_eq!(answer_of(&prompt, 1), None);

    assert_eq!(prompt.apply(Action::SelectOrdinal(1)), Event::AllDecided);
    assert_eq!(answer_of(&prompt, 1), Some("B2"));
}

#[test]
fn submitting_the_only_entry_settles_the_whole_batch() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Next);
    assert_eq!(prompt.selected_label(), Some("No"));
    assert_eq!(prompt.apply(Action::Submit), Event::AllDecided);
    assert_eq!(answer_of(&prompt, 0), Some("No"));
}

#[test]
fn submitting_walks_the_batch_one_entry_at_a_time() {
    let mut prompt = QuestionPrompt::new();
    prompt.sync(
        &quiet(),
        &[
            QuestionBatchEntry::new("First?", vec![QuestionOption::new("A1"), QuestionOption::new("A2")]),
            QuestionBatchEntry::new("Second?", vec![QuestionOption::new("B1"), QuestionOption::new("B2")]),
        ],
        FreeformSlot::Offered,
    );

    assert_eq!(prompt.apply(Action::Submit), Event::Answered(0));
    assert_eq!(prompt.current_index, 1);

    prompt.move_choice(ChoiceDirection::Next);
    assert_eq!(prompt.selected_label(), Some("B2"));
    assert_eq!(prompt.apply(Action::Submit), Event::AllDecided);

    assert_eq!(answer_of(&prompt, 0), Some("A1"));
    assert_eq!(answer_of(&prompt, 1), Some("B2"));
}

#[test]
fn cancelling_ends_the_whole_batch_from_anywhere_in_it() {
    let mut prompt = QuestionPrompt::new();
    batch(&mut prompt, &["Q0?", "Q1?"], &["One"]);

    prompt.apply(Action::Submit);
    assert_eq!(prompt.apply(Action::Cancel), Event::Cancelled);

    let mut typing = QuestionPrompt::new();
    sample(&mut typing);
    typing.move_choice(ChoiceDirection::Previous);
    typing.apply(typed('a'));
    assert_eq!(typing.apply(Action::Cancel), Event::Cancelled);
}

#[test]
fn a_batch_that_has_not_changed_is_not_rebuilt() {
    let mut prompt = QuestionPrompt::new();
    batch(&mut prompt, &["Q0?"], &["One"]);
    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "kept");

    batch(&mut prompt, &["Q0?"], &["One"]);
    assert_eq!(draft_of(&prompt, 0), "kept");

    batch(&mut prompt, &["Q1?"], &["One"]);
    assert_eq!(draft_of(&prompt, 0), "");
}

#[test]
fn every_entry_gets_the_freeform_slot_unless_the_batch_withholds_it() {
    let mut prompt = QuestionPrompt::new();
    let entries = [
        QuestionBatchEntry::new("Q0?", vec![QuestionOption::new("One")]),
        QuestionBatchEntry::new("Q1?", vec![QuestionOption::new("Two")]),
    ];

    prompt.sync(&quiet(), &entries, FreeformSlot::Offered);
    for entry in &prompt.entries {
        assert_eq!(entry.choices.len(), 2);
        assert!(entry.choices[1].is_freeform());
        assert_eq!(entry.choices[1].label(), FREEFORM_LABEL);
    }

    prompt.sync(&quiet(), &entries, FreeformSlot::Withheld);
    for entry in &prompt.entries {
        assert_eq!(entry.choices.len(), 1);
        assert!(!entry.choices[0].is_freeform());
    }
}

#[test]
fn a_batch_shown_with_the_slot_is_rebuilt_when_the_same_batch_arrives_without_it() {
    let mut prompt = QuestionPrompt::new();
    let entries = [QuestionBatchEntry::new("Q0?", vec![QuestionOption::new("One")])];

    prompt.sync(&quiet(), &entries, FreeformSlot::Offered);
    prompt.sync(&quiet(), &entries, FreeformSlot::Withheld);
    assert_eq!(prompt.entries[0].choices.len(), 1);
}

#[test]
fn the_highlight_wraps_at_both_ends() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    assert!(!prompt.is_freeform_selected());
    prompt.move_choice(ChoiceDirection::Previous);
    assert_eq!(choice_index(&prompt), 3);
    assert!(prompt.is_freeform_selected());
    prompt.move_choice(ChoiceDirection::Next);
    assert_eq!(choice_index(&prompt), 0);
    assert_eq!(prompt.selected_label(), Some("Yes"));
}

#[test]
fn typed_characters_land_in_the_draft_before_it_is_submitted() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "hola");

    assert_eq!(draft_of(&prompt, 0), "hola");
    assert_eq!(cursor_of(&prompt, 0), 4);
    assert_eq!(prompt.current_index, 0);
    assert_eq!(prompt.freeform_draft_len(), 4);
}

#[test]
fn digits_type_into_the_freeform_slot_rather_than_picking_a_choice() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    assert_eq!(prompt.apply(Action::SelectOrdinal(3)), Event::Redraw);
    assert!(prompt.is_freeform_selected());
    assert_eq!(prompt.apply(typed('4')), Event::Redraw);
    assert_eq!(prompt.apply(typed('2')), Event::Redraw);
    assert_eq!(draft_of(&prompt, 0), "42");

    assert_eq!(prompt.apply(Action::Submit), Event::AllDecided);
    assert_eq!(answer_of(&prompt, 0), Some("42"));
}

#[test]
fn a_keystroke_that_is_not_printable_ascii_is_not_a_typed_character() {
    assert_eq!(TypedCharacter::new('\u{1f}'), None);
    assert_eq!(TypedCharacter::new('\u{7f}'), None);
    assert_eq!(TypedCharacter::new('\n'), None);
    assert_eq!(TypedCharacter::new('é'), None);
    assert_eq!(TypedCharacter::new(' ').map(TypedCharacter::scalar), Some(' '));
    assert_eq!(TypedCharacter::new('~').map(TypedCharacter::scalar), Some('~'));
}

#[test]
fn typing_does_not_move_the_highlight() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    assert_eq!(choice_index(&prompt), 3);

    prompt.apply(typed('k'));
    assert_eq!(choice_index(&prompt), 3);
    assert_eq!(draft_of(&prompt, 0), "k");
}

#[test]
fn submitting_the_freeform_slot_stores_text_but_keeps_a_blank_choice_unanswered() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);
    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "xy");
    assert_eq!(prompt.apply(Action::Submit), Event::AllDecided);
    assert_eq!(answer_of(&prompt, 0), Some("xy"));

    let mut empty = QuestionPrompt::new();
    sample(&mut empty);
    empty.move_choice(ChoiceDirection::Previous);
    assert_eq!(empty.apply(Action::Submit), Event::Nothing);
    assert_eq!(answer_of(&empty, 0), None);
}

#[test]
fn moving_off_the_freeform_slot_keeps_the_draft_for_coming_back_to() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "hi");

    prompt.move_choice(ChoiceDirection::Previous);
    assert_eq!(choice_index(&prompt), 2);
    assert_eq!(draft_of(&prompt, 0), "hi");
    assert_eq!(prompt.freeform_draft_len(), 0);

    prompt.move_choice(ChoiceDirection::Next);
    assert_eq!(choice_index(&prompt), 3);
    assert!(prompt.is_freeform_selected());
    assert_eq!(draft_of(&prompt, 0), "hi");
}

#[test]
fn backspace_takes_the_character_before_the_cursor() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "abc");
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::Backward)));

    assert_eq!(draft_of(&prompt, 0), "ab");
    assert_eq!(cursor_of(&prompt, 0), 2);
}

#[test]
fn word_and_line_deletions_reach_what_they_say_they_do() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);
    prompt.move_choice(ChoiceDirection::Previous);

    assert_eq!(prompt.insert_freeform("alpha beta", 64), InsertOutcome::Inserted);
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::TokenLeft)));
    assert_eq!(draft_of(&prompt, 0), "alpha ");
    assert_eq!(cursor_of(&prompt, 0), 6);

    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::WordLeft)));
    assert_eq!(draft_of(&prompt, 0), "");
    assert_eq!(cursor_of(&prompt, 0), 0);

    assert_eq!(
        prompt.insert_freeform("one two\nthree four", 64),
        InsertOutcome::Inserted
    );
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Start)));
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::WordRight)));
    assert_eq!(draft_of(&prompt, 0), "two\nthree four");

    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::End)));
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::WordLeft)));
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::ToLineStart)));
    assert_eq!(draft_of(&prompt, 0), "two\nfour");
    assert_eq!(cursor_of(&prompt, 0), "two\n".len());

    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::ToLineEnd)));
    assert_eq!(draft_of(&prompt, 0), "two\n");

    prompt.clear_freeform_draft(&quiet(), "test_cleanup");
    assert_eq!(prompt.insert_freeform("alpha\nbeta", 64), InsertOutcome::Inserted);
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Start)));
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::WordRight)));
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::ToLineEnd)));
    assert_eq!(draft_of(&prompt, 0), "alphabeta");
    assert_eq!(cursor_of(&prompt, 0), "alpha".len());
}

#[test]
fn a_word_deletion_stops_at_the_word_and_leaves_the_scalars_before_it() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);
    prompt.move_choice(ChoiceDirection::Previous);

    assert_eq!(
        prompt.insert_freeform("one e\u{301}lan 🙂", 64),
        InsertOutcome::Inserted
    );
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::WordLeft)));
    assert_eq!(draft_of(&prompt, 0), "one e\u{301}lan ");
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::WordLeft)));
    assert_eq!(draft_of(&prompt, 0), "one ");
}

#[test]
fn the_cursor_moves_by_characters_and_stops_at_both_ends() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "abcd");

    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Left)));
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Left)));
    assert_eq!(cursor_of(&prompt, 0), 2);

    prompt.apply(typed('X'));
    assert_eq!(draft_of(&prompt, 0), "abXcd");
    assert_eq!(cursor_of(&prompt, 0), 3);

    for _ in 0..4 {
        prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Right)));
    }
    assert_eq!(cursor_of(&prompt, 0), 5);
}

#[test]
fn anything_but_a_vertical_move_gives_up_the_column_it_was_holding() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    assert_eq!(prompt.insert_freeform("first\nxy\nthird", 64), InsertOutcome::Inserted);

    let view = prompt.freeform_cursor_view().expect("the slot is selected");
    prompt.apply_freeform_cursor_move(view.cursor, 5);
    assert_eq!(prompt.entries[0].preferred_column, Some(5));
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Left)));
    assert_eq!(prompt.entries[0].preferred_column, None);

    let moved = prompt.freeform_cursor_view().expect("the slot is selected");
    prompt.apply_freeform_cursor_move(moved.cursor, 5);
    assert_eq!(prompt.entries[0].preferred_column, Some(5));
    prompt.apply(typed('!'));
    assert_eq!(prompt.entries[0].preferred_column, None);
}

#[test]
fn a_cursor_move_lands_on_a_character_and_never_inside_one() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);
    prompt.move_choice(ChoiceDirection::Previous);
    assert_eq!(prompt.insert_freeform("A🙂B", 64), InsertOutcome::Inserted);

    prompt.apply_freeform_cursor_move(3, 1);
    assert_eq!(cursor_of(&prompt, 0), 1);
    prompt.apply_freeform_cursor_move(usize::MAX, 9);
    assert_eq!(cursor_of(&prompt, 0), "A🙂B".len());
}

#[test]
fn the_freeform_slot_edits_whole_scalars_and_whole_clusters() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);
    prompt.move_choice(ChoiceDirection::Previous);

    assert_eq!(prompt.insert_freeform("A🙂B", 64), InsertOutcome::Inserted);
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Left)));
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Left)));
    assert_eq!(cursor_of(&prompt, 0), 1);
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Right)));
    assert_eq!(cursor_of(&prompt, 0), 5);
    assert_eq!(
        prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::Backward))),
        Event::Redraw
    );
    assert_eq!(draft_of(&prompt, 0), "AB");
    assert_eq!(cursor_of(&prompt, 0), 1);

    prompt.clear_freeform_draft(&quiet(), "test_cleanup");
    assert_eq!(prompt.insert_freeform("alpha beta 👨‍👩‍👧‍👦", 128), InsertOutcome::Inserted);
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::WordLeft)));
    assert_eq!(cursor_of(&prompt, 0), "alpha beta ".len());
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::Forward)));
    assert_eq!(draft_of(&prompt, 0), "alpha beta ");
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Start)));
    assert_eq!(cursor_of(&prompt, 0), 0);
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::WordRight)));
    assert_eq!(cursor_of(&prompt, 0), "alpha".len());
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::End)));
    assert_eq!(cursor_of(&prompt, 0), draft_of(&prompt, 0).len());
}

#[test]
fn a_pasted_payload_lands_at_the_cursor() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "ab");
    prompt.apply(Action::EditFreeform(FreeformEdit::Move(CursorMove::Left)));

    assert_eq!(prompt.insert_freeform("one\ntwo", 64), InsertOutcome::Inserted);
    assert_eq!(draft_of(&prompt, 0), "aone\ntwob");
    assert_eq!(cursor_of(&prompt, 0), 8);
}

#[test]
fn a_bounded_slot_refuses_without_taking_part_of_what_was_offered() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    assert_eq!(prompt.apply_within(typed('a'), 1), Event::Redraw);
    assert_eq!(prompt.apply_within(typed('b'), 1), Event::LimitExceeded);
    assert_eq!(prompt.insert_freeform("é", 2), InsertOutcome::LimitExceeded);
    assert_eq!(draft_of(&prompt, 0), "a");
    assert_eq!(cursor_of(&prompt, 0), 1);
    assert!(prompt.is_freeform_selected());
}

#[test]
fn nothing_reaches_the_freeform_slot_while_a_choice_is_highlighted() {
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    assert_eq!(prompt.insert_freeform("hello", 64), InsertOutcome::Inactive);
    assert_eq!(prompt.freeform_cursor_view(), None);
    prompt.apply_freeform_cursor_move(0, 3);
    assert_eq!(prompt.entries[0].preferred_column, None);
    prompt.clear_freeform_draft(&quiet(), "ignored");
    assert_eq!(draft_of(&prompt, 0), "");
}

#[test]
fn stepping_back_leaves_the_answer_already_given_where_it_was() {
    let mut prompt = QuestionPrompt::new();
    batch(&mut prompt, &["Q0?", "Q1?"], &["One", "Two"]);

    assert_eq!(prompt.retreat(), Event::Nothing);
    assert_eq!(prompt.apply(Action::Submit), Event::Answered(0));
    assert_eq!(prompt.current_index, 1);
    assert_eq!(prompt.retreat(), Event::Redraw);
    assert_eq!(prompt.current_index, 0);
    assert_eq!(answer_of(&prompt, 0), Some("One"));
}

#[test]
fn a_draft_thrown_away_unsent_is_traced_with_the_reason_it_went() {
    let (tracer, sink) = traced();
    let mut prompt = QuestionPrompt::new();
    sample(&mut prompt);

    prompt.move_choice(ChoiceDirection::Previous);
    prompt.apply(typed('x'));
    prompt.discard(&tracer, "cancelled");

    assert!(
        sink.lines()
            .iter()
            .any(|line| { line.contains("question draft discarded reason=cancelled entry=0 bytes=1") })
    );
}

#[test]
fn a_draft_that_no_longer_matches_the_answer_that_went_is_traced_as_changed() {
    let (tracer, sink) = traced();
    let mut prompt = QuestionPrompt::new();

    sample(&mut prompt);
    prompt.move_choice(ChoiceDirection::Previous);
    prompt.apply(typed('x'));
    prompt.move_choice(ChoiceDirection::Next);
    prompt.apply(Action::Submit);
    prompt.reset_after_submission(&tracer);

    let entries = [
        QuestionBatchEntry::new("Q0?", vec![QuestionOption::new("One")]),
        QuestionBatchEntry::new("Q1?", vec![QuestionOption::new("One")]),
    ];

    prompt.sync(&tracer, &entries, FreeformSlot::Offered);
    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "ok");
    prompt.apply(Action::Submit);
    prompt.apply(Action::NextEntry);
    prompt.apply(typed('x'));
    prompt.apply(Action::NextEntry);
    prompt.apply(Action::Submit);
    prompt.reset_after_submission(&tracer);

    prompt.sync(&tracer, &entries, FreeformSlot::Offered);
    prompt.move_choice(ChoiceDirection::Previous);
    prompt.apply(typed('q'));
    prompt.apply(Action::Submit);
    prompt.apply(Action::NextEntry);
    prompt.apply(Action::EditFreeform(FreeformEdit::Delete(Deletion::Backward)));
    prompt.apply(Action::NextEntry);
    prompt.apply(Action::Submit);
    prompt.reset_after_submission(&tracer);

    sample(&mut prompt);
    prompt.move_choice(ChoiceDirection::Previous);
    type_text(&mut prompt, "yz");
    prompt.apply(Action::Submit);
    prompt.reset_after_submission(&tracer);

    let traced = sink.lines().join("\n");
    let held = |needle: &str| traced.contains(needle);
    assert!(held(
        "question draft discarded reason=accepted_submission_unselected entry=0 bytes=1"
    ));
    assert!(!held(
        "question draft discarded reason=accepted_submission_unselected entry=0 bytes=2"
    ));
    assert!(held(
        "question draft discarded reason=accepted_submission_changed entry=0 bytes=3"
    ));
    assert!(!held(
        "question draft discarded reason=accepted_submission_changed entry=0 bytes=2"
    ));
    assert!(held(
        "question draft discarded reason=accepted_submission_changed entry=0 bytes=0"
    ));
}
