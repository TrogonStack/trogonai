use super::*;

fn entry() -> QuestionBatchEntry {
    QuestionBatchEntry::new(
        "Which backend?",
        vec![
            QuestionOption::new("vercel").described("the hosted gateway"),
            QuestionOption::new("macos"),
        ],
    )
}

#[test]
fn an_answer_naming_a_choice_that_was_never_offered_is_not_one_of_the_options() {
    let asked = entry();

    assert!(asked.offers(&QuestionAnswer::new("Which backend?", "macos")));
    assert!(!asked.offers(&QuestionAnswer::new("Which backend?", "aws")));
}

#[test]
fn an_answer_to_a_different_question_is_not_an_answer_to_this_one() {
    assert!(!entry().offers(&QuestionAnswer::new("Which model?", "macos")));
}

#[test]
fn a_choice_that_speaks_for_itself_carries_no_description() {
    let asked = entry();

    assert_eq!(
        asked.option("vercel").and_then(|o| o.description.as_deref()),
        Some("the hosted gateway")
    );
    assert_eq!(asked.option("macos").and_then(|o| o.description.as_deref()), None);
    assert!(asked.option("aws").is_none());
}
