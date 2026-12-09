//! The tool result a question batch turns into.
//!
//! What the model sees is JSON: the questions that were asked, each paired with
//! the answer given, in the order they were asked. The pairing is the whole
//! point, so the encoder refuses a set of answers that does not line up with
//! the questions rather than guessing which answer belongs to which question.

use trogonai_harness_types::question::{QuestionAnswer, QuestionBatchEntry};

pub(crate) use crate::constants::MAX_QUESTIONS;

/// Answers came back for a different number of questions than were asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{answers} answers came back for {questions} questions")]
pub struct AnswerCountMismatchError {
    /// How many questions were asked.
    pub questions: usize,
    /// How many answers came back.
    pub answers: usize,
}

/// Former name of [`AnswerCountMismatchError`].
pub type AnswerCountMismatch = AnswerCountMismatchError;

/// Pairs each question with its answer, as the JSON the model reads.
pub fn encode(entries: &[QuestionBatchEntry], answers: &[String]) -> Result<String, AnswerCountMismatchError> {
    if entries.len() != answers.len() {
        return Err(AnswerCountMismatchError {
            questions: entries.len(),
            answers: answers.len(),
        });
    }

    let answered: Vec<QuestionAnswer> = entries
        .iter()
        .zip(answers)
        .map(|(entry, answer)| QuestionAnswer::new(entry.question.clone(), answer.clone()))
        .collect();
    #[expect(
        clippy::expect_used,
        reason = "questions and answers are text, which always serializes"
    )]
    let encoded = serde_json::to_string(&answered).expect("questions and answers are text");
    Ok(encoded)
}

/// Reads back what [`encode`] wrote, and nothing else.
///
/// A tool result that is not a question batch is not an error: the same field
/// carries the sentence a cancelled batch leaves behind, and the caller needs
/// to be able to tell the two apart.
#[must_use]
pub fn decode(output: &str) -> Option<Vec<QuestionAnswer>> {
    let value: serde_json::Value = serde_json::from_str(output).ok()?;
    let items = value.as_array()?;
    if items.is_empty() || items.len() > MAX_QUESTIONS {
        return None;
    }

    items
        .iter()
        .map(|item| {
            let object = item.as_object()?;
            let question = object.get("question")?.as_str()?;
            let answer = object.get("answer")?.as_str()?;
            Some(QuestionAnswer::new(question, answer))
        })
        .collect()
}

#[cfg(test)]
mod tests;
