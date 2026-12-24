//! Confirmation boundaries for typed question answers.

#![allow(clippy::expect_used)]

use trogonai_harness_agent::question_prompt::{Action, ChoiceDirection, Event, FreeformSlot, QuestionPrompt};
use trogonai_harness_host::Tracer;
use trogonai_harness_types::question::{QuestionBatchEntry, QuestionOption};

fn prompt(questions: &[&str], options: &[&str]) -> QuestionPrompt {
    let mut prompt = QuestionPrompt::new();
    let entries: Vec<_> = questions
        .iter()
        .map(|question| {
            QuestionBatchEntry::new(
                *question,
                options.iter().map(|label| QuestionOption::new(*label)).collect(),
            )
        })
        .collect();
    prompt.sync(&Tracer::disabled(), &entries, FreeformSlot::Offered);
    prompt
}

#[test]
fn blank_custom_choices_stay_editable_until_a_real_answer_is_confirmed() {
    for draft in ["", " \t\r\n "] {
        let mut prompt = prompt(&["Proceed?"], &["Yes", "No"]);
        prompt.move_choice(ChoiceDirection::Previous);
        prompt.insert_freeform(draft, 128);

        assert_eq!(prompt.apply(Action::Submit), Event::Nothing);
        assert!(prompt.is_active());
        assert!(prompt.is_freeform_selected());
        assert!(prompt.answers().is_none());
        let current = prompt.projection().expect("active question");
        assert_eq!(current.index, 0);
        assert_eq!(current.current.expect("current entry").draft, draft);

        prompt.insert_freeform("continue", 128);
        assert_eq!(prompt.apply(Action::Submit), Event::AllDecided);
        assert_eq!(prompt.answers(), Some(vec![format!("{draft}continue").as_str()]));
    }
}

#[test]
fn clearing_a_confirmed_custom_answer_does_not_replace_it_or_advance_the_batch() {
    let mut prompt = prompt(&["First?", "Second?"], &["Yes"]);
    prompt.move_choice(ChoiceDirection::Previous);
    prompt.insert_freeform("confirmed", 128);
    assert_eq!(prompt.apply(Action::Submit), Event::Answered(0));
    assert_eq!(prompt.retreat(), Event::Redraw);
    prompt.clear_freeform_draft(&Tracer::disabled(), "test_edit");

    assert_eq!(prompt.apply(Action::Submit), Event::Nothing);
    assert_eq!(prompt.projection().expect("active question").index, 0);
    assert_eq!(prompt.question_answers()[0].answer, "confirmed");
    assert!(prompt.answers().is_none());

    assert_eq!(prompt.apply(Action::SelectOrdinal(0)), Event::Answered(0));
    assert_eq!(prompt.apply(Action::SelectOrdinal(0)), Event::AllDecided);
    assert_eq!(prompt.answers(), Some(vec!["Yes", "Yes"]));
}

#[test]
fn value_only_questions_keep_their_blank_submission_contract() {
    for draft in ["", " \t\r\n "] {
        let mut prompt = prompt(&["Optional value"], &[]);
        prompt.insert_freeform(draft, 128);
        assert_eq!(prompt.apply(Action::Submit), Event::AllDecided);
        assert_eq!(prompt.answers(), Some(vec![draft]));
    }
}
