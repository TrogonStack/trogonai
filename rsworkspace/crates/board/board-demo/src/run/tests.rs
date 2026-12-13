use std::path::PathBuf;

use super::{Outcome, log_tail};
use crate::constants::NONCE_PREFIX;
use crate::model::Seen;

fn outcome(answer: &str, read_file_offered: bool) -> Outcome {
    Outcome {
        task: "task".to_owned(),
        state: "completed".to_owned(),
        answers: vec![answer.to_owned()],
        seen: Seen {
            requests: 1,
            read_file_offered,
            read_file_called: false,
        },
        nonce: "abc123".to_owned(),
        codename: "cobalt-xyz".to_owned(),
        run_dir: PathBuf::new(),
    }
}

#[test]
fn passes_when_the_answer_quotes_the_task_id_and_codename() {
    let answer = format!("Task {NONCE_PREFIX}abc123 is done. Codename cobalt-xyz.");
    assert!(outcome(&answer, true).verify().is_ok());
}

#[test]
fn fails_without_the_codename_even_when_read_file_was_not_offered() {
    let answer = format!("Task {NONCE_PREFIX}abc123 is done.");
    let err = outcome(&answer, false).verify().unwrap_err().to_string();
    assert!(err.contains("cobalt-xyz"), "{err}");
}

#[test]
fn log_tail_keeps_a_short_log_whole() {
    assert_eq!(log_tail("a\nb\n", 5), "a\nb");
}

#[test]
fn log_tail_keeps_the_last_lines_and_counts_the_rest() {
    assert_eq!(log_tail("a\nb\nc\nd\n", 2), "[2 earlier lines left out]\nc\nd");
}
