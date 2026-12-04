//! The `ask_user_question` tool: read a batch of questions, put them to
//! somebody, hand back what they chose.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use trogonai_harness_contracts::presentation::{CallPresentation, LabelArgKind};
use trogonai_harness_contracts::tool::PermissionTarget;
use trogonai_harness_contracts::{Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_text::ProseDisplay;
use trogonai_harness_text::is_terminal_safe;
use trogonai_harness_types::question::{QuestionBatchEntry, QuestionOption};
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::question_answer::{AnswerCountMismatchError, MAX_QUESTIONS, encode};

use crate::constants::{
    ASK_USER_QUESTION_DESCRIPTION_TAIL, LABEL_DESCRIPTION, OPTION_COUNT, OPTION_DESCRIPTION, QUESTION_COUNT,
    QUESTION_DESCRIPTION, TRIMMED,
};
pub use crate::constants::{CANCEL_SENTINEL, LEGACY_PERMISSION_REQUEST_SENTINEL, NOT_AVAILABLE_SENTINEL};

fn ask_user_question_description() -> String {
    format!("Ask the user 1-{MAX_QUESTIONS}{ASK_USER_QUESTION_DESCRIPTION_TAIL}")
}

/// Why a set of arguments is not a batch of questions anybody can be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QuestionBatchError {
    /// The arguments are not a JSON object.
    #[error("(ask_user_question: invalid arguments; provide {{questions}})")]
    InvalidArguments,
    /// There is no `questions` field.
    #[error("(ask_user_question: missing required array \"questions\")")]
    MissingQuestions,
    /// `questions` is there and is not an array.
    #[error("(ask_user_question: \"questions\" must be an array)")]
    QuestionsNotArray,
    /// The batch carries no questions, or more than a person will sit through.
    #[error("(ask_user_question: provide 1 to {} questions)", MAX_QUESTIONS)]
    QuestionCount,
    /// An entry in `questions` is not an object.
    #[error("(ask_user_question: each question must be an object with a \"question\" and \"options\")")]
    QuestionNotObject,
    /// A question has no `question` field.
    #[error("(ask_user_question: each question requires a \"question\" string)")]
    MissingQuestionText,
    /// A question's `question` is not a string.
    #[error("(ask_user_question: question \"question\" must be a string)")]
    QuestionTextNotString,
    /// A question's text is blank once trimmed.
    #[error("(ask_user_question: question text must not be empty)")]
    EmptyQuestionText,
    /// A question has no `options` field.
    #[error("(ask_user_question: each question requires an \"options\" array)")]
    MissingOptions,
    /// A question's `options` is not an array.
    #[error("(ask_user_question: \"options\" must be an array)")]
    OptionsNotArray,
    /// A question offers too few or too many choices.
    #[error("(ask_user_question: provide 2 to 6 options per question)")]
    OptionCount,
    /// An entry in `options` is not an object.
    #[error("(ask_user_question: each option must be an object with a \"label\")")]
    OptionNotObject,
    /// An option has no `label` field.
    #[error("(ask_user_question: each option requires a \"label\" string)")]
    MissingOptionLabel,
    /// An option's `label` is not a string.
    #[error("(ask_user_question: option \"label\" must be a string)")]
    OptionLabelNotString,
    /// An option's label is blank once trimmed.
    #[error("(ask_user_question: option labels must not be empty)")]
    EmptyOptionLabel,
    /// Two options on one question read the same.
    #[error("(ask_user_question: option labels must be unique within a question)")]
    DuplicateOptionLabel,
}

/// What came back from putting a batch of questions to somebody.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answered {
    /// One answer per question, in the order they were asked.
    Given(Vec<String>),
    /// The batch reached somebody and they chose not to answer it.
    Declined,
}

/// Why a batch of questions produced no answer at all.
///
/// Both states a front end can actually be in are here, and the sentence the model reads is the
/// error's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AskFailureError {
    /// Nobody could be reached to put the batch to.
    #[error("nobody could be asked")]
    Unreachable,
    /// Somebody asked to stop before the batch was answered.
    #[error("the batch was interrupted")]
    Interrupted,
}

/// Former name of [`AskFailureError`].
pub type AskFailure = AskFailureError;

/// Why a well-formed batch produced no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AskQuestionError {
    /// The batch never reached anybody, or was stopped.
    #[error(transparent)]
    Asking(#[from] AskFailureError),
    /// The answers that came back do not line up with the questions.
    #[error(transparent)]
    Mismatched(#[from] AnswerCountMismatchError),
}

/// Whoever puts a batch of questions to a person.
///
/// The context is the implementor here and the allocation is Rust's, so what is left is the one
/// question the seam actually asks.
#[async_trait]
pub trait QuestionAsker: Send + Sync {
    /// Puts `entries` to somebody and waits for what they chose.
    ///
    /// # Errors
    ///
    /// [`AskFailureError`] when nobody could be reached, or when the batch was
    /// stopped before it was answered.
    async fn ask(&self, entries: &[QuestionBatchEntry]) -> Result<Answered, AskFailureError>;
}

/// Runs a batch of questions written as tool arguments.
///
/// Arguments that are not a batch are not an error: the sentence saying why comes back as the
/// result, which is what the model reads and corrects.
///
/// # Errors
///
/// [`AskQuestionError`] when the batch reached nobody, was stopped, or was
/// answered with the wrong number of answers.
pub async fn ask_question_batch(args_json: &str, asker: &dyn QuestionAsker) -> Result<String, AskQuestionError> {
    let entries = match parse_question_batch(args_json) {
        Ok(entries) => entries,
        Err(error) => return Ok(error.to_string()),
    };
    match asker.ask(&entries).await? {
        Answered::Given(answers) => Ok(encode(&entries, &answers)?),
        Answered::Declined => Ok(CANCEL_SENTINEL.to_owned()),
    }
}

/// Whether arguments still carry the removed `permission_request_id` field.
#[must_use]
pub fn has_legacy_permission_request_id(args_json: &str) -> bool {
    let Ok(root) = serde_json::from_str::<Value>(args_json) else {
        return false;
    };
    root.as_object()
        .is_some_and(|arguments| arguments.contains_key("permission_request_id"))
}

/// Reads a batch of questions out of a call's arguments.
///
/// # Errors
///
/// [`QuestionBatchError`] naming the first thing wrong with the batch.
pub fn parse_question_batch(args_json: &str) -> Result<Vec<QuestionBatchEntry>, QuestionBatchError> {
    let root: Value = serde_json::from_str(args_json).map_err(|_| QuestionBatchError::InvalidArguments)?;
    let arguments = root.as_object().ok_or(QuestionBatchError::InvalidArguments)?;

    let questions = arguments.get("questions").ok_or(QuestionBatchError::MissingQuestions)?;
    let decoded;
    let questions = match questions {
        Value::String(text) => {
            decoded = serde_json::from_str::<Value>(text).map_err(|_| QuestionBatchError::QuestionsNotArray)?;
            &decoded
        }
        value => value,
    }
    .as_array()
    .ok_or(QuestionBatchError::QuestionsNotArray)?;
    if !QUESTION_COUNT.contains(&questions.len()) {
        return Err(QuestionBatchError::QuestionCount);
    }

    let mut entries = Vec::with_capacity(questions.len());
    for asked in questions {
        let asked = asked.as_object().ok_or(QuestionBatchError::QuestionNotObject)?;
        let question = asked
            .get("question")
            .ok_or(QuestionBatchError::MissingQuestionText)?
            .as_str()
            .ok_or(QuestionBatchError::QuestionTextNotString)?
            .trim_matches(TRIMMED);
        if question.is_empty() {
            return Err(QuestionBatchError::EmptyQuestionText);
        }

        let offered = asked
            .get("options")
            .ok_or(QuestionBatchError::MissingOptions)?
            .as_array()
            .ok_or(QuestionBatchError::OptionsNotArray)?;
        if !OPTION_COUNT.contains(&offered.len()) {
            return Err(QuestionBatchError::OptionCount);
        }

        let mut options: Vec<QuestionOption> = Vec::with_capacity(offered.len());
        for choice in offered {
            let choice = choice.as_object().ok_or(QuestionBatchError::OptionNotObject)?;
            let label = choice
                .get("label")
                .ok_or(QuestionBatchError::MissingOptionLabel)?
                .as_str()
                .ok_or(QuestionBatchError::OptionLabelNotString)?
                .trim_matches(TRIMMED);
            if label.is_empty() {
                return Err(QuestionBatchError::EmptyOptionLabel);
            }
            let label = shown(label);
            if options
                .iter()
                .any(|existing| existing.label.eq_ignore_ascii_case(&label))
            {
                return Err(QuestionBatchError::DuplicateOptionLabel);
            }

            let description = choice
                .get("description")
                .and_then(Value::as_str)
                .map(|text| text.trim_matches(TRIMMED))
                .filter(|text| !text.is_empty())
                .map(shown);
            options.push(QuestionOption { label, description });
        }

        entries.push(QuestionBatchEntry::new(shown(question), options));
    }

    Ok(entries)
}

/// The model's words as a terminal will print them and not obey them.
fn shown(text: &str) -> String {
    if is_terminal_safe(text.as_bytes()) {
        return text.to_owned();
    }
    ProseDisplay::encode(text, usize::MAX).into_string()
}

/// Asks a person to choose between the paths the model can see.
pub struct AskUserQuestionTool {
    spec: ToolSpec,
    asker: Option<Arc<dyn QuestionAsker>>,
}

impl std::fmt::Debug for AskUserQuestionTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AskUserQuestionTool")
            .field("asker", &self.asker.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for AskUserQuestionTool {
    fn default() -> Self {
        Self::new()
    }
}

/// A JSON Schema string property.
#[derive(Serialize)]
struct TextSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    description: &'static str,
}

/// The properties of one answer option.
#[derive(Serialize)]
struct OptionProperties {
    label: TextSchema,
    description: TextSchema,
}

/// The schema of one answer option.
#[derive(Serialize)]
struct OptionSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: OptionProperties,
    required: [&'static str; 1],
}

/// The schema of the options list of one question.
#[derive(Serialize)]
struct OptionsSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "minItems")]
    min_items: usize,
    #[serde(rename = "maxItems")]
    max_items: usize,
    items: OptionSchema,
}

/// The properties of one question.
#[derive(Serialize)]
struct QuestionProperties {
    question: TextSchema,
    options: OptionsSchema,
}

/// The schema of one question.
#[derive(Serialize)]
struct QuestionSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: QuestionProperties,
    required: [&'static str; 2],
}

/// The schema of the questions list.
#[derive(Serialize)]
struct QuestionsSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(rename = "minItems")]
    min_items: usize,
    #[serde(rename = "maxItems")]
    max_items: usize,
    items: QuestionSchema,
}

/// The properties of the tool input.
#[derive(Serialize)]
struct InputProperties {
    questions: QuestionsSchema,
}

/// The schema of the tool input.
#[derive(Serialize)]
struct InputSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: InputProperties,
    required: [&'static str; 1],
}

impl AskUserQuestionTool {
    /// The tool as it ships, with nobody to ask.
    #[must_use]
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            fallible_new,
            reason = "the tool name is a shipped literal that is a valid tool name, so the expectation cannot fail for any caller"
        )
    )]
    pub fn new() -> Self {
        let option_schema = OptionSchema {
            kind: "object",
            properties: OptionProperties {
                label: TextSchema {
                    kind: "string",
                    description: LABEL_DESCRIPTION,
                },
                description: TextSchema {
                    kind: "string",
                    description: OPTION_DESCRIPTION,
                },
            },
            required: ["label"],
        };
        let input_schema = InputSchema {
            kind: "object",
            properties: InputProperties {
                questions: QuestionsSchema {
                    kind: "array",
                    min_items: *QUESTION_COUNT.start(),
                    max_items: *QUESTION_COUNT.end(),
                    items: QuestionSchema {
                        kind: "object",
                        properties: QuestionProperties {
                            question: TextSchema {
                                kind: "string",
                                description: QUESTION_DESCRIPTION,
                            },
                            options: OptionsSchema {
                                kind: "array",
                                min_items: *OPTION_COUNT.start(),
                                max_items: *OPTION_COUNT.end(),
                                items: option_schema,
                            },
                        },
                        required: ["question", "options"],
                    },
                },
            },
            required: ["questions"],
        };
        Self {
            spec: ToolSpec {
                name: ToolName::new("ask_user_question".to_owned()).expect("a shipped tool name is a tool name"),
                description: ask_user_question_description(),
                input_schema: serde_json::to_value(input_schema).unwrap_or(Value::Null),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
            },
            asker: None,
        }
    }

    /// The same tool, putting its questions to `asker`.
    #[must_use]
    pub fn asking(mut self, asker: Arc<dyn QuestionAsker>) -> Self {
        self.asker = Some(asker);
        self
    }
}

#[async_trait(?Send)]
impl Tool for AskUserQuestionTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Ask)
            .labelled("Asking", "Asked")
            .naming(LabelArgKind::None, "")
    }

    fn validate(&self, arguments: &Value) -> Result<(), String> {
        if has_legacy_permission_request_id(&arguments.to_string()) {
            return Err(LEGACY_PERMISSION_REQUEST_SENTINEL.to_owned());
        }
        Ok(())
    }

    async fn call(&self, arguments: Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let Some(asker) = self.asker.as_ref() else {
            return Ok(ToolOutcome::text(NOT_AVAILABLE_SENTINEL));
        };
        match ask_question_batch(&arguments.to_string(), asker.as_ref()).await {
            Ok(body) => Ok(ToolOutcome::text(body)),
            Err(AskQuestionError::Asking(AskFailureError::Interrupted)) => Err(ToolError::Cancelled),
            Err(error) => Err(ToolError::Failed(format!("ask_user_question failed: {error}"))),
        }
    }
}

#[cfg(test)]
mod tests;
