//! Asking the user a question the model cannot answer for itself.

use serde::{Deserialize, Serialize};

/// One choice offered for a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    /// What the choice is called.
    pub label: String,
    /// What choosing it means, when that is not obvious from the label.
    pub description: Option<String>,
}

impl QuestionOption {
    /// A choice that speaks for itself.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: None,
        }
    }

    /// The same choice, saying what it means.
    #[must_use]
    pub fn described(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// One question and what may be answered to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionBatchEntry {
    /// What is being asked.
    pub question: String,
    /// What may be answered.
    pub options: Vec<QuestionOption>,
}

impl QuestionBatchEntry {
    /// A question with the choices it offers.
    pub fn new(question: impl Into<String>, options: Vec<QuestionOption>) -> Self {
        Self {
            question: question.into(),
            options,
        }
    }

    /// The offered choice by that label, if it was offered.
    #[must_use]
    pub fn option(&self, label: &str) -> Option<&QuestionOption> {
        self.options.iter().find(|option| option.label == label)
    }

    /// Whether the answer is one of the choices this question offered.
    #[must_use]
    pub fn offers(&self, answer: &QuestionAnswer) -> bool {
        answer.question == self.question && self.option(&answer.answer).is_some()
    }
}

/// One answer given to a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    /// The question it answers.
    pub question: String,
    /// The label of the choice taken.
    pub answer: String,
}

impl QuestionAnswer {
    /// An answer to a question.
    pub fn new(question: impl Into<String>, answer: impl Into<String>) -> Self {
        Self {
            question: question.into(),
            answer: answer.into(),
        }
    }
}

#[cfg(test)]
mod tests;
