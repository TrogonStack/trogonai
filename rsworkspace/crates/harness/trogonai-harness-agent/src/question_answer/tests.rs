use super::*;
use trogonai_harness_types::question::QuestionOption;

fn entry(question: &str) -> QuestionBatchEntry {
    QuestionBatchEntry::new(question, vec![QuestionOption::new("Yes")])
}

#[test]
fn answers_keep_their_order_and_their_escaping() {
    let entries = [entry("Which depth?"), entry("Ship it?")];
    let answers = ["Thorough".to_owned(), "Yes\nnow".to_owned()];
    assert_eq!(
        encode(&entries, &answers).unwrap(),
        r#"[{"question":"Which depth?","answer":"Thorough"},{"question":"Ship it?","answer":"Yes\nnow"}]"#
    );
}

#[test]
fn what_was_encoded_reads_back() {
    let entries = [entry("Which depth?"), entry("Ship it?")];
    let answers = ["Thorough".to_owned(), "Yes\nnow".to_owned()];
    let encoded = encode(&entries, &answers).unwrap();
    assert_eq!(
        decode(&encoded),
        Some(vec![
            QuestionAnswer::new("Which depth?", "Thorough"),
            QuestionAnswer::new("Ship it?", "Yes\nnow"),
        ])
    );
}

fn encoded_batch(count: usize) -> String {
    let entries: Vec<_> = (0..count).map(|i| entry(&format!("Q{i}?"))).collect();
    let answers: Vec<_> = (0..count).map(|i| format!("A{i}")).collect();
    encode(&entries, &answers).unwrap()
}

#[test]
fn a_batch_at_the_limit_reads_back_whole() {
    let decoded = decode(&encoded_batch(MAX_QUESTIONS)).expect("a full batch decodes");
    assert_eq!(decoded.len(), 20);
    assert_eq!(decoded[19], QuestionAnswer::new("Q19?", "A19"));
}

#[test]
fn a_batch_past_the_limit_is_not_a_batch() {
    assert_eq!(decode(&encoded_batch(MAX_QUESTIONS + 1)), None);
}

#[test]
fn answers_that_do_not_line_up_are_refused() {
    assert_eq!(
        encode(&[entry("Continue?")], &[]),
        Err(AnswerCountMismatchError {
            questions: 1,
            answers: 0,
        })
    );
}

#[test]
fn nothing_but_a_question_batch_decodes() {
    assert_eq!(decode("(user cancelled the question)"), None);
    assert_eq!(decode("[]"), None);
    assert_eq!(decode(r#"[{"question":"Q"}]"#), None);
    assert_eq!(decode(r#"[{"question":"Q","answer":1}]"#), None);
    assert_eq!(decode(r#"[{"question":"Q","answer":"A"}] trailing"#), None);
    assert_eq!(decode(r#"{"question":"Q","answer":"A"}"#), None);
}
