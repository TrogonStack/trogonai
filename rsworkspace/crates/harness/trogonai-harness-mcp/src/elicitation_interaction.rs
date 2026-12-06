//! Putting an MCP server's questions to the person, and its answers back.

use std::sync::atomic::AtomicBool;

use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::question::{QuestionBatchEntry, QuestionOption};

use crate::call_result::{
    InputOrigin, InputRequired, LegacyUrlCompletionSignal, LegacyUrlCompletionStatus, LegacyUrlPhase,
};
use crate::elicitation::{self, Action, Capabilities, Field, FieldKind, FormSchema, HostClassification, Mode, Request};
use crate::mrtr::{self, InputRequest, RequestPayload};

mod constants;
use constants::{
    ACCEPT_RESPONSE, BROWSER_RETRIES, CANCEL_RESPONSE, DECLINE_RESPONSE, SKIPPED_VALUE, STRING_IS_ALWAYS_JSON,
    WORST_CASE_ESCAPE_GROWTH,
};

/// Why a question could not be answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Error {
    /// The elicitation core refused the request or the answer.
    #[error(transparent)]
    Elicitation(#[from] elicitation::Error),
    /// The request set itself could not be read.
    #[error(transparent)]
    Requests(#[from] mrtr::Error),
    /// The host could not be asked to open a browser at all.
    #[error("the browser could not be opened")]
    BrowserOpenFailed,
    /// What came back is not one of the answers that was offered.
    #[error("the answer is not one this question offered")]
    InvalidAnswer,
    /// Nobody answered before the deadline.
    #[error("nobody answered before the deadline")]
    McpInputTimedOut,
    /// Something the server wrote is too long to show safely.
    #[error("the text is too long to show safely")]
    PresentationLimitExceeded,
    /// The question could not be put.
    #[error("the question could not be put")]
    QuestionFailed,
    /// The form was still not filled in after every attempt.
    #[error("the form was not completed within its attempts")]
    RetryLimitExceeded,
    /// The server asked for something this client does not answer.
    #[error("this client does not answer that kind of request")]
    UnsupportedInputRequest,
}

/// Why a batch of questions produced no answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum QuestionError {
    /// The deadline passed with the question still on screen.
    #[error("nobody answered before the deadline")]
    TimedOut,
    /// The question could not be put at all.
    #[error("the question could not be put")]
    Failed,
}

/// The name this error type had before error types carried the `Error` suffix.
pub type QuestionFailure = QuestionError;

impl From<QuestionError> for Error {
    fn from(failure: QuestionError) -> Self {
        match failure {
            QuestionError::TimedOut => Self::McpInputTimedOut,
            QuestionError::Failed => Self::QuestionFailed,
        }
    }
}

/// The host could not be asked to open a browser.
///
/// Distinct from the host answering that it did not open one: that is a turn in
/// the conversation, and this is the end of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the browser could not be opened")]
pub struct BrowserError;

impl From<BrowserError> for Error {
    fn from(_: BrowserError) -> Self {
        Self::BrowserOpenFailed
    }
}

/// Whoever can put a question to the person.
#[async_trait::async_trait(?Send)]
pub trait Questioner {
    /// Asks every entry and collects one answer for each, in order.
    ///
    /// `None` means the person withdrew rather than answering, which is never an
    /// error: withdrawing is one of the things a question is for.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError`] when the deadline passed or the question
    /// could not be put.
    async fn ask(
        &self,
        entries: &[QuestionBatchEntry],
        deadline_ms: i64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<Vec<String>>, QuestionError>;
}

/// Whoever can send the person to a URL.
#[async_trait::async_trait(?Send)]
pub trait Browser {
    /// Asks the host to open `url`, answering whether it did.
    ///
    /// # Errors
    ///
    /// Returns [`BrowserError`] when the host could not be asked.
    async fn open(&self, url: &str) -> Result<bool, BrowserError>;
}

/// Everything answering a server's questions needs beyond the questions.
#[derive(Clone, Copy)]
pub struct Options<'seams> {
    /// Who puts the questions.
    pub questioner: &'seams dyn Questioner,
    /// Who opens a URL.
    pub browser: &'seams dyn Browser,
    /// Which elicitation modes this side can render.
    pub capabilities: Capabilities,
    /// How many times a form may be handed back before giving up on it.
    pub max_form_attempts: usize,
    /// Whether single-select forms with at most three choices submit directly.
    pub compact_forms: bool,
}

impl<'seams> Options<'seams> {
    /// How many attempts a form gets when nobody says otherwise.
    pub const DEFAULT_MAX_FORM_ATTEMPTS: usize = 8;

    /// The usual options: the default attempt ceiling, and these seams.
    #[must_use]
    pub fn new(questioner: &'seams dyn Questioner, browser: &'seams dyn Browser, capabilities: Capabilities) -> Self {
        Self {
            questioner,
            browser,
            capabilities,
            max_form_attempts: Self::DEFAULT_MAX_FORM_ATTEMPTS,
            compact_forms: false,
        }
    }
}

/// Answers every question one call left outstanding, as the object the server
/// asked for.
///
/// # Errors
///
/// Returns [`Error`] when the requests cannot be read, the person cannot be
/// asked, or what comes back is not an answer to what was asked.
pub async fn respond(
    origin: &InputOrigin<'_>,
    required: &InputRequired,
    options: Options<'_>,
) -> Result<String, Error> {
    let requests =
        mrtr::parse_request_json_for_wire(&required.input_requests_json, origin.wire, &mrtr::Limits::default())?;
    if requests.is_empty() {
        return Err(Error::UnsupportedInputRequest);
    }
    if required.legacy_url_phase == LegacyUrlPhase::AwaitCompletion {
        let signal = required
            .legacy_url_completion_signal
            .as_deref()
            .ok_or(Error::InvalidAnswer)?;
        return answer_legacy_url_completion(
            origin.server_name,
            &requests,
            signal,
            origin.deadline_ms,
            options.questioner,
        )
        .await;
    }

    let mut out = String::from("{");
    let mut cancelled = false;
    for (index, request) in requests.iter().enumerate() {
        let response_json = if cancelled {
            CANCEL_RESPONSE.to_owned()
        } else {
            let RequestPayload::ElicitationCreate(asked) = &request.payload else {
                return Err(Error::UnsupportedInputRequest);
            };
            if !options.capabilities.supports(asked.mode) {
                return Err(elicitation::Error::UnsupportedMode.into());
            }
            let answered = match asked.mode {
                Mode::Form => answer_form(origin, asked, options).await?,
                Mode::Url => answer_url(origin, asked, options).await?,
                Mode::Unknown => return Err(elicitation::Error::UnsupportedMode.into()),
            };
            if answered == CANCEL_RESPONSE {
                cancelled = true;
            }
            answered
        };
        if index > 0 {
            out.push(',');
        }
        push_json_string(&mut out, &request.key);
        out.push(':');
        out.push_str(&response_json);
    }
    out.push('}');
    Ok(out)
}

/// One field's answer, as the JSON it will be sent as.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FieldValue {
    /// Whether this field has been through the questions at all.
    answered: bool,
    /// The answer, absent when the field was deliberately skipped.
    json: Option<String>,
}

/// What came back for one field.
enum FieldAnswer {
    /// The person withdrew from the whole form.
    Cancelled,
    /// The person declined the whole form from a compact prompt.
    Declined,
    /// The field was answered, or deliberately skipped.
    Value(Option<String>),
}

/// What to do with a field that already has a value.
enum KeepCurrentDecision {
    /// Leave it as it is.
    Keep,
    /// Ask for it again.
    Edit,
    /// Withdraw from the form.
    Cancelled,
}

/// The kinds of field a person answers with a single reply.
///
/// Naming the set that survives that branch is what removes them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OneValueKind {
    /// Typed text.
    Text,
    /// A typed JSON number, whole or not.
    Number,
    /// One of True and False.
    Boolean,
    /// One of a fixed set.
    Choice,
}

impl OneValueKind {
    /// `None` for the one kind that is answered choice by choice instead.
    const fn of(kind: FieldKind) -> Option<Self> {
        match kind {
            FieldKind::String => Some(Self::Text),
            FieldKind::Number | FieldKind::Integer => Some(Self::Number),
            FieldKind::Boolean => Some(Self::Boolean),
            FieldKind::SingleSelect => Some(Self::Choice),
            FieldKind::MultiSelect => None,
        }
    }

    /// What the "fill this in myself" option is called for this kind.
    const fn value_action_label(self) -> &'static str {
        match self {
            Self::Choice => "Select value",
            Self::Text | Self::Number | Self::Boolean => "Enter value",
        }
    }
}

/// One offered choice, as its local label and the value it stands for.
struct PresentedChoice {
    /// What the person picks.
    local_label: String,
    /// What that means on the wire.
    wire_value: String,
}

/// Everything a question needs beyond its own text.
///
/// The server name and the request message are already terminal-safe here: they
/// are escaped once where the request is taken apart, rather than once per
/// question that quotes them.
#[derive(Clone, Copy)]
struct Asking<'ask> {
    /// Who puts the question.
    questioner: &'ask dyn Questioner,
    /// The server that wants to know, escaped.
    server_name: &'ask str,
    /// Why it wants to know, escaped.
    message: &'ask str,
    /// When to give up.
    deadline_ms: i64,
    /// What says the whole operation is over.
    cancel: Option<&'ask AtomicBool>,
}

impl Asking<'_> {
    /// Puts one question and returns the answers, or `None` if nobody answered.
    async fn ask(&self, question: &str, options: Vec<QuestionOption>) -> Result<Option<Vec<String>>, Error> {
        ask_one(self.questioner, question, options, self.deadline_ms, self.cancel).await
    }

    /// The suffix every field question carries about whether it may be skipped.
    const fn requiredness(required: bool) -> &'static str {
        if required { " (required)" } else { " (optional)" }
    }
}

/// Puts one question, whoever is asking it.
async fn ask_one(
    questioner: &dyn Questioner,
    question: &str,
    options: Vec<QuestionOption>,
    deadline_ms: i64,
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<String>>, Error> {
    let entries = [QuestionBatchEntry::new(question, options)];
    Ok(questioner.ask(&entries, deadline_ms, cancel).await?)
}

/// Fills in a form, reviews it, and sends it, or does not.
async fn answer_form(origin: &InputOrigin<'_>, request: &Request, options: Options<'_>) -> Result<String, Error> {
    let server_name = terminal_safe(origin.server_name)?;
    let message = terminal_safe(&request.message)?;
    let schema_json = request.requested_schema_json.as_deref().ok_or(Error::InvalidAnswer)?;
    let form = elicitation::parse_form_schema(request.wire, schema_json, &elicitation::Limits::default())?;
    let compact = options.compact_forms
        && form.fields.len() == 1
        && form.fields[0].kind == FieldKind::SingleSelect
        && form.fields[0].choices.len() <= 3;
    let asking = Asking {
        questioner: options.questioner,
        server_name: &server_name,
        message: &message,
        deadline_ms: origin.deadline_ms,
        cancel: origin.lifecycle_cancel_flag,
    };

    let mut values = vec![FieldValue::default(); form.fields.len()];
    for _ in 0..options.max_form_attempts {
        let mut cancelled = false;
        let mut invalid = false;
        for (field, current) in form.fields.iter().zip(values.iter_mut()) {
            let answer = match answer_field(field, current, asking, compact).await {
                Ok(answer) => answer,
                Err(Error::InvalidAnswer) => {
                    invalid = true;
                    break;
                }
                Err(err) => return Err(err),
            };
            match answer {
                FieldAnswer::Cancelled => {
                    cancelled = true;
                    break;
                }
                FieldAnswer::Declined => {
                    return Ok(DECLINE_RESPONSE.to_owned());
                }
                FieldAnswer::Value(value) => {
                    current.json = value;
                    current.answered = true;
                }
            }
        }
        if cancelled {
            return Ok(CANCEL_RESPONSE.to_owned());
        }
        if invalid || !values.iter().all(|value| value.answered) {
            if !retry_invalid_form(asking).await? {
                return Ok(CANCEL_RESPONSE.to_owned());
            }
            continue;
        }

        let response = build_accepted_form_response(&form, &values);
        if elicitation::validate_response(request, &response, &elicitation::Limits::default()).is_err() {
            if !retry_invalid_form(asking).await? {
                return Ok(CANCEL_RESPONSE.to_owned());
            }
            continue;
        }
        if compact {
            return Ok(response);
        }

        let review_question = build_review_question(&form, &values, asking)?;
        let review_options = vec![
            QuestionOption::new("Submit"),
            QuestionOption::new("Edit"),
            QuestionOption::new("Decline"),
            QuestionOption::new("Cancel"),
        ];
        let Some(review) = asking.ask(&review_question, review_options).await? else {
            return Ok(CANCEL_RESPONSE.to_owned());
        };
        if review.len() != 1 {
            continue;
        }
        match review[0].as_str() {
            "Submit" => return Ok(response),
            "Decline" => return Ok(DECLINE_RESPONSE.to_owned()),
            "Cancel" => return Ok(CANCEL_RESPONSE.to_owned()),
            _ => continue,
        }
    }
    Err(Error::RetryLimitExceeded)
}

/// Asks for one field, offering whatever ways of filling it the schema allows.
async fn answer_field(
    field: &Field,
    current: &FieldValue,
    asking: Asking<'_>,
    compact: bool,
) -> Result<FieldAnswer, Error> {
    if !current.answered && compact {
        return answer_compact_field(field, asking).await;
    }
    if current.answered {
        match ask_to_keep_current_value(field, current.json.as_deref(), asking).await? {
            KeepCurrentDecision::Cancelled => return Ok(FieldAnswer::Cancelled),
            KeepCurrentDecision::Keep => return Ok(FieldAnswer::Value(current.json.clone())),
            KeepCurrentDecision::Edit => {}
        }
    }
    let Some(kind) = OneValueKind::of(field.kind) else {
        return answer_multi_select(field, asking).await;
    };

    let display_name = terminal_safe(field.display_name())?;
    let display_description = field.description.as_deref().map(terminal_safe).transpose()?;
    let requiredness = Asking::requiredness(field.required);
    let question = match &display_description {
        Some(description) => format!(
            "MCP server {} requests {display_name}{requiredness}, {description}\nReason: {}",
            asking.server_name, asking.message
        ),
        None => format!(
            "MCP server {} requests {display_name}{requiredness}\nReason: {}",
            asking.server_name, asking.message
        ),
    };

    if field.default_json.is_some() || !field.required {
        let fill_question = format!(
            "MCP server {}: choose how to fill {display_name}{requiredness}.\nReason: {}",
            asking.server_name, asking.message
        );
        let mut fill_options = vec![QuestionOption::new(kind.value_action_label())];
        if field.default_json.is_some() {
            fill_options.push(QuestionOption::new("Use default"));
        }
        if !field.required {
            fill_options.push(QuestionOption::new("Skip"));
        }
        let Some(fill_answers) = asking.ask(&fill_question, fill_options).await? else {
            return Ok(FieldAnswer::Cancelled);
        };
        if fill_answers.len() != 1 {
            return Err(Error::InvalidAnswer);
        }
        let chosen = fill_answers[0].as_str();
        if chosen == "Use default"
            && let Some(default_json) = field.default_json.as_deref()
        {
            return Ok(FieldAnswer::Value(Some(default_json.to_owned())));
        }
        if chosen == "Skip" && !field.required {
            return Ok(FieldAnswer::Value(None));
        }
        if chosen != kind.value_action_label() {
            return Err(Error::InvalidAnswer);
        }
    }

    let mut option_list = Vec::new();
    let mut presented_choices = Vec::new();
    match kind {
        OneValueKind::Boolean => {
            option_list.push(QuestionOption::new("True"));
            option_list.push(QuestionOption::new("False"));
        }
        OneValueKind::Choice => {
            for (index, choice) in field.choices.iter().enumerate() {
                let label = choice_label(index, &choice.title)?;
                let description = choice.description.as_deref().map(terminal_safe).transpose()?;
                presented_choices.push(PresentedChoice {
                    local_label: label.clone(),
                    wire_value: choice.value.clone(),
                });
                let mut option = QuestionOption::new(label);
                option.description = description;
                option_list.push(option);
            }
        }
        OneValueKind::Text | OneValueKind::Number => {}
    }

    let Some(answers) = asking.ask(&question, option_list).await? else {
        return Ok(FieldAnswer::Cancelled);
    };
    if answers.len() != 1 {
        return Err(Error::InvalidAnswer);
    }
    let answer = answers[0].as_str();
    let result = match kind {
        OneValueKind::Text => json_string(answer),
        OneValueKind::Number => validate_number_answer(answer)?,
        OneValueKind::Boolean => match answer {
            "True" => "true".to_owned(),
            "False" => "false".to_owned(),
            _ => return Err(Error::InvalidAnswer),
        },
        OneValueKind::Choice => choice_json(&presented_choices, answer)?,
    };
    match elicitation::validate_field_json(field, &result, &elicitation::Limits::default()) {
        Ok(()) => Ok(FieldAnswer::Value(Some(result))),
        Err(elicitation::Error::InvalidResponse) => Err(Error::InvalidAnswer),
        Err(err) => Err(err.into()),
    }
}

enum CompactAction {
    Value(Option<String>),
    Decline,
    Cancel,
}

async fn answer_compact_field(field: &Field, asking: Asking<'_>) -> Result<FieldAnswer, Error> {
    assert_eq!(field.kind, FieldKind::SingleSelect);
    let display_name = terminal_safe(field.display_name())?;
    let description = field.description.as_deref().map(terminal_safe).transpose()?;
    let requiredness = Asking::requiredness(field.required);
    let question = match &description {
        Some(description) => format!(
            "MCP server {} requests {display_name}{requiredness}, {description}\nReason: {}\nChoose an option to submit.",
            asking.server_name, asking.message
        ),
        None => format!(
            "MCP server {} requests {display_name}{requiredness}\nReason: {}\nChoose an option to submit.",
            asking.server_name, asking.message
        ),
    };
    let mut choices = Vec::new();
    let mut actions = Vec::new();
    for (index, choice) in field.choices.iter().enumerate() {
        let label = choice_label(index, &choice.title)?;
        let description = choice.description.as_deref().map(terminal_safe).transpose()?;
        let mut option = QuestionOption::new(label);
        option.description = description;
        choices.push(option);
        actions.push(CompactAction::Value(Some(choice.value.clone())));
    }
    if let Some(default) = field.default_json.as_deref() {
        choices.push(QuestionOption::new("Use default").described(default));
        actions.push(CompactAction::Value(Some(default.to_owned())));
    }
    if !field.required {
        choices.push(QuestionOption::new("Skip").described("Submit without this optional field"));
        actions.push(CompactAction::Value(None));
    }
    choices.push(QuestionOption::new("Decline"));
    choices.push(QuestionOption::new("Cancel"));
    actions.push(CompactAction::Decline);
    actions.push(CompactAction::Cancel);
    let Some(answers) = asking.ask(&question, choices).await? else {
        return Ok(FieldAnswer::Cancelled);
    };
    if answers.len() != 1 {
        return Err(Error::InvalidAnswer);
    }
    let parsed: serde_json::Value = serde_json::from_str(&answers[0]).map_err(|_| Error::InvalidAnswer)?;
    let index = parsed
        .get("option")
        .and_then(serde_json::Value::as_u64)
        .ok_or(Error::InvalidAnswer)? as usize;
    let action = actions.get(index).ok_or(Error::InvalidAnswer)?;
    match action {
        CompactAction::Decline => Ok(FieldAnswer::Declined),
        CompactAction::Cancel => Ok(FieldAnswer::Cancelled),
        CompactAction::Value(Some(value)) => {
            elicitation::validate_field_json(field, value, &elicitation::Limits::default()).map_err(
                |err| match err {
                    elicitation::Error::InvalidResponse => Error::InvalidAnswer,
                    other => other.into(),
                },
            )?;
            Ok(FieldAnswer::Value(Some(value.clone())))
        }
        CompactAction::Value(None) => Ok(FieldAnswer::Value(None)),
    }
}

/// Offers to leave a field as it is, on a second pass through the form.
async fn ask_to_keep_current_value(
    field: &Field,
    current_json: Option<&str>,
    asking: Asking<'_>,
) -> Result<KeepCurrentDecision, Error> {
    let display_name = terminal_safe(field.display_name())?;
    let display_value = match current_json {
        Some(json) => terminal_safe(json)?,
        None => SKIPPED_VALUE.to_owned(),
    };
    let question = format!(
        "MCP server {}: current value for {display_name} is {display_value}. Keep it or edit it?",
        asking.server_name
    );
    let options = vec![
        QuestionOption::new("Keep current"),
        QuestionOption::new("Edit value"),
        QuestionOption::new("Cancel"),
    ];
    let Some(answers) = asking.ask(&question, options).await? else {
        return Ok(KeepCurrentDecision::Cancelled);
    };
    if answers.len() != 1 {
        return Err(Error::InvalidAnswer);
    }
    match answers[0].as_str() {
        "Keep current" => Ok(KeepCurrentDecision::Keep),
        "Edit value" => Ok(KeepCurrentDecision::Edit),
        "Cancel" => Ok(KeepCurrentDecision::Cancelled),
        _ => Err(Error::InvalidAnswer),
    }
}

/// Asks about each option of a multi-select field in turn.
async fn answer_multi_select(field: &Field, asking: Asking<'_>) -> Result<FieldAnswer, Error> {
    let display_name = terminal_safe(field.display_name())?;
    if field.default_json.is_some() || !field.required {
        let requiredness = Asking::requiredness(field.required);
        let question = format!(
            "MCP server {}: choose how to fill {display_name}{requiredness}.\nReason: {}",
            asking.server_name, asking.message
        );
        let mut fill_options = Vec::new();
        if field.default_json.is_some() {
            fill_options.push(QuestionOption::new("Use default"));
        }
        fill_options.push(QuestionOption::new("Choose values"));
        if !field.required {
            fill_options.push(QuestionOption::new("Skip"));
        }
        let Some(answers) = asking.ask(&question, fill_options).await? else {
            return Ok(FieldAnswer::Cancelled);
        };
        if answers.len() != 1 {
            return Err(Error::InvalidAnswer);
        }
        let chosen = answers[0].as_str();
        if chosen == "Use default"
            && let Some(default_json) = field.default_json.as_deref()
        {
            return Ok(FieldAnswer::Value(Some(default_json.to_owned())));
        }
        if chosen == "Skip" && !field.required {
            return Ok(FieldAnswer::Value(None));
        }
        if chosen != "Choose values" {
            return Err(Error::InvalidAnswer);
        }
    }

    let mut selected = Vec::new();
    for choice in &field.choices {
        let display_title = terminal_safe(&choice.title)?;
        let question = format!(
            "MCP server {}: include {display_title} in {display_name}?\nReason: {}",
            asking.server_name, asking.message
        );
        let options = vec![QuestionOption::new("Include"), QuestionOption::new("Exclude")];
        let Some(answers) = asking.ask(&question, options).await? else {
            return Ok(FieldAnswer::Cancelled);
        };
        if answers.len() != 1 {
            return Err(Error::InvalidAnswer);
        }
        match answers[0].as_str() {
            "Include" => selected.push(choice.value.as_str()),
            "Exclude" => {}
            _ => return Err(Error::InvalidAnswer),
        }
    }
    if let Some(minimum) = field.min_items
        && selected.len() < minimum
    {
        return Err(Error::InvalidAnswer);
    }
    if let Some(maximum) = field.max_items
        && selected.len() > maximum
    {
        return Err(Error::InvalidAnswer);
    }

    let mut out = String::from("[");
    for (index, value) in selected.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_json_string(&mut out, value);
    }
    out.push(']');
    Ok(FieldAnswer::Value(Some(out)))
}

/// Offers another pass at a form that did not satisfy its schema.
async fn retry_invalid_form(asking: Asking<'_>) -> Result<bool, Error> {
    let question = format!(
        "A response for MCP server {} did not satisfy the requested form constraints. Edit the form or cancel?",
        asking.server_name
    );
    let options = vec![QuestionOption::new("Edit"), QuestionOption::new("Cancel")];
    let Some(answers) = asking.ask(&question, options).await? else {
        return Ok(false);
    };
    Ok(answers.len() == 1 && answers[0] == "Edit")
}

/// Renders the filled-in form as the response the server asked for.
fn build_accepted_form_response(form: &FormSchema, values: &[FieldValue]) -> String {
    let mut out = String::from(r#"{"action":"accept","content":{"#);
    let mut wrote = false;
    for (field, value) in form.fields.iter().zip(values) {
        let Some(json) = value.json.as_deref() else {
            continue;
        };
        if wrote {
            out.push(',');
        }
        push_json_string(&mut out, &field.name);
        out.push(':');
        out.push_str(json);
        wrote = true;
    }
    out.push_str("}}");
    out
}

/// Builds the only place entered form values are ever shown.
///
/// It goes straight to the question adapter and is dropped with the decision; it
/// is never kept in runtime, status, or model state.
fn build_review_question(form: &FormSchema, values: &[FieldValue], asking: Asking<'_>) -> Result<String, Error> {
    let mut out = format!(
        "Review the completed form requested by MCP server {}.\nReason: {}\nCurrent values:\n",
        asking.server_name, asking.message
    );
    for (field, value) in form.fields.iter().zip(values) {
        out.push_str("- ");
        out.push_str(&terminal_safe(field.display_name())?);
        out.push_str(": ");
        match value.json.as_deref() {
            Some(json) => out.push_str(&terminal_safe(json)?),
            None => out.push_str(SKIPPED_VALUE),
        }
        out.push('\n');
    }
    out.push_str("Choose Submit, Edit, Decline, or Cancel.");
    Ok(out)
}

/// Reads a typed number, keeping the lexeme the person wrote.
///
/// The constraint and whole-number checks run straight afterwards in the
/// elicitation core, which needs the original lexeme to run them against.
fn validate_number_answer(answer: &str) -> Result<String, Error> {
    let trimmed = answer.trim_matches([' ', '\t', '\r', '\n']);
    if trimmed.is_empty() {
        return Err(Error::InvalidAnswer);
    }
    let parsed: serde_json::Value = serde_json::from_str(trimmed).map_err(|_| Error::InvalidAnswer)?;
    if !parsed.is_number() {
        return Err(Error::InvalidAnswer);
    }
    Ok(trimmed.to_owned())
}

/// The wire value behind the choice the person picked.
fn choice_json(choices: &[PresentedChoice], answer: &str) -> Result<String, Error> {
    let value = selected_choice_value(choices, answer).ok_or(Error::InvalidAnswer)?;
    Ok(json_string(value))
}

/// Finds the choice by the label it was shown under.
fn selected_choice_value<'choices>(choices: &'choices [PresentedChoice], answer: &str) -> Option<&'choices str> {
    choices
        .iter()
        .find(|choice| choice.local_label == answer)
        .map(|choice| choice.wire_value.as_str())
}

/// Numbers a choice, so two options that read the same are still tellable apart.
fn choice_label(choice_index: usize, raw_title: &str) -> Result<String, Error> {
    let title = terminal_safe(raw_title)?;
    Ok(format!("[{}] {title}", choice_index + 1))
}

/// Asks for consent to open a URL, and opens it.
async fn answer_url(origin: &InputOrigin<'_>, request: &Request, options: Options<'_>) -> Result<String, Error> {
    let url = request.url.as_deref().ok_or(Error::InvalidAnswer)?;
    let host = request.url_host.as_deref().ok_or(Error::InvalidAnswer)?;
    let display_server_name = terminal_safe(origin.server_name)?;
    let display_host = terminal_safe(host)?;
    let display_url = terminal_safe(url)?;
    let warning = match elicitation::classify_host(host) {
        HostClassification::Ordinary => "",
        HostClassification::Punycode => "\nWarning: This host uses Punycode and may disguise its destination.",
        HostClassification::NonAscii => {
            "\nWarning: This host contains non-ASCII characters and may be visually ambiguous."
        }
    };
    let question = format!(
        "MCP server {display_server_name} requests an external browser action. Target host: {display_host}\nComplete URL: {display_url}{warning}\nOpen it? trogonai will not fetch this URL or see browser contents."
    );
    let consent_options = vec![QuestionOption::new("Open URL"), QuestionOption::new("Decline")];
    let Some(answers) = ask_one(
        options.questioner,
        &question,
        consent_options,
        origin.deadline_ms,
        origin.lifecycle_cancel_flag,
    )
    .await?
    else {
        return Ok(CANCEL_RESPONSE.to_owned());
    };
    if answers.len() != 1 {
        return Err(Error::InvalidAnswer);
    }
    match answers[0].as_str() {
        "Decline" => return Ok(DECLINE_RESPONSE.to_owned()),
        "Open URL" => {}
        _ => return Err(Error::InvalidAnswer),
    }

    if options.browser.open(url).await? {
        return Ok(ACCEPT_RESPONSE.to_owned());
    }

    let failure_question = format!(
        "trogonai-agent could not open the browser for {display_host}. The URL was not fetched. Continue manually, retry the browser, or cancel?"
    );
    for _ in 0..BROWSER_RETRIES {
        let failure_options = vec![
            QuestionOption::new("Continue manually"),
            QuestionOption::new("Retry browser"),
            QuestionOption::new("Cancel"),
        ];
        let Some(decision) = ask_one(
            options.questioner,
            &failure_question,
            failure_options,
            origin.deadline_ms,
            origin.lifecycle_cancel_flag,
        )
        .await?
        else {
            return Ok(CANCEL_RESPONSE.to_owned());
        };
        if decision.len() != 1 {
            continue;
        }
        let chosen = decision[0].as_str();
        if chosen == "Continue manually" {
            return Ok(ACCEPT_RESPONSE.to_owned());
        }
        if chosen == "Cancel" {
            return Ok(CANCEL_RESPONSE.to_owned());
        }
        if chosen == "Retry browser" && options.browser.open(url).await? {
            return Ok(ACCEPT_RESPONSE.to_owned());
        }
    }
    Ok(CANCEL_RESPONSE.to_owned())
}

/// Waits out a legacy URL flow the server has to confirm.
async fn answer_legacy_url_completion(
    server_name: &str,
    requests: &[InputRequest],
    signal: &LegacyUrlCompletionSignal,
    deadline_ms: i64,
    questioner: &dyn Questioner,
) -> Result<String, Error> {
    for request in requests {
        let RequestPayload::ElicitationCreate(asked) = &request.payload else {
            return Err(Error::UnsupportedInputRequest);
        };
        if asked.mode != Mode::Url {
            return Err(Error::UnsupportedInputRequest);
        }
    }
    match signal.status() {
        LegacyUrlCompletionStatus::Completed => {
            return Ok(render_uniform_responses(requests, Action::Accept));
        }
        LegacyUrlCompletionStatus::Cancelled => {
            return Ok(render_uniform_responses(requests, Action::Cancel));
        }
        LegacyUrlCompletionStatus::Pending => {}
    }

    let display_server_name = terminal_safe(server_name)?;
    let question = format!(
        "Complete the browser flow requested by MCP server {display_server_name}. trogonai will continue automatically if the server confirms every URL request. Otherwise choose I completed it / Retry, or Cancel."
    );
    let options = vec![
        QuestionOption::new("I completed it / Retry"),
        QuestionOption::new("Cancel"),
    ];
    let Some(answers) = ask_one(questioner, &question, options, deadline_ms, Some(signal.wake_flag())).await? else {
        return Ok(render_uniform_responses(requests, settled_action(signal)));
    };
    if signal.status() == LegacyUrlCompletionStatus::Completed {
        return Ok(render_uniform_responses(requests, Action::Accept));
    }
    if answers.len() != 1 {
        return Err(Error::InvalidAnswer);
    }
    match answers[0].as_str() {
        "I completed it / Retry" => Ok(render_uniform_responses(requests, Action::Accept)),
        "Cancel" => Ok(render_uniform_responses(requests, Action::Cancel)),
        _ => Err(Error::InvalidAnswer),
    }
}

/// What a flow nobody answered has settled as: only the server can say it
/// finished, and anything else is a withdrawal.
fn settled_action(signal: &LegacyUrlCompletionSignal) -> Action {
    match signal.status() {
        LegacyUrlCompletionStatus::Completed => Action::Accept,
        LegacyUrlCompletionStatus::Pending | LegacyUrlCompletionStatus::Cancelled => Action::Cancel,
    }
}

/// Answers every request the same way, which is what a URL flow settles as.
fn render_uniform_responses(requests: &[InputRequest], action: Action) -> String {
    let mut out = String::from("{");
    for (index, request) in requests.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_json_string(&mut out, &request.key);
        out.push_str(r#":{"action":"#);
        push_json_string(&mut out, action.label());
        out.push('}');
    }
    out.push('}');
    out
}

/// Escapes text a server wrote, refusing it outright rather than showing a
/// shortened version of what somebody is being asked to consent to.
fn terminal_safe(raw: &str) -> Result<String, Error> {
    let ceiling = raw
        .len()
        .checked_mul(WORST_CASE_ESCAPE_GROWTH)
        .ok_or(Error::PresentationLimitExceeded)?;
    let encoded = TerminalSafe::encode(raw.as_bytes(), ceiling);
    if encoded.was_truncated() {
        return Err(Error::PresentationLimitExceeded);
    }
    Ok(encoded.into_string())
}

/// One string as the JSON string it is sent as.
fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect(STRING_IS_ALWAYS_JSON)
}

/// The same, appended.
fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&json_string(value));
}

#[cfg(test)]
mod tests;
