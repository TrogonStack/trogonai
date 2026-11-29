use std::path::PathBuf;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

/// An asker that answers every question with its first option.
#[derive(Default)]
struct FirstChoice {
    asked: Mutex<Vec<QuestionBatchEntry>>,
}

#[async_trait]
impl QuestionAsker for FirstChoice {
    async fn ask(&self, entries: &[QuestionBatchEntry]) -> Result<Answered, AskFailureError> {
        self.asked
            .lock()
            .expect("the recorder is not poisoned")
            .extend_from_slice(entries);
        Ok(Answered::Given(
            entries.iter().map(|entry| entry.options[0].label.clone()).collect(),
        ))
    }
}

/// An asker that reaches somebody who says nothing.
struct Silent;

#[async_trait]
impl QuestionAsker for Silent {
    async fn ask(&self, _entries: &[QuestionBatchEntry]) -> Result<Answered, AskFailureError> {
        Ok(Answered::Declined)
    }
}

/// An asker that fails one fixed way.
struct Failing(AskFailureError);

#[async_trait]
impl QuestionAsker for Failing {
    async fn ask(&self, _entries: &[QuestionBatchEntry]) -> Result<Answered, AskFailureError> {
        Err(self.0)
    }
}

/// An asker that answers a different number of questions than it was asked.
struct Miscounting;

#[async_trait]
impl QuestionAsker for Miscounting {
    async fn ask(&self, _entries: &[QuestionBatchEntry]) -> Result<Answered, AskFailureError> {
        Ok(Answered::Given(Vec::new()))
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("a static session id"),
        call_id: ToolCallId::new("c1").expect("a static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/workspace")],
        home: None,
        tool_result_store: None,
    }
}

fn answered(args_json: &str) -> String {
    block_on(ask_question_batch(args_json, &FirstChoice::default()))
        .expect("the fixture answers every batch it is given")
}

fn batch_of(count: usize) -> String {
    let question = serde_json::json!({
        "question": "Q?",
        "options": [{"label": "Yes"}, {"label": "No"}],
    });
    serde_json::json!({ "questions": vec![question; count] }).to_string()
}

#[test]
fn twenty_questions_validate_and_twenty_one_name_the_limit() {
    assert_eq!(parse_question_batch(&batch_of(20)).unwrap().len(), 20);
    assert_eq!(
        parse_question_batch(&batch_of(21)).unwrap_err().to_string(),
        "(ask_user_question: provide 1 to 20 questions)"
    );
}

#[test]
fn a_full_batch_is_answered_and_the_answers_decode() {
    let output = answered(&batch_of(20));
    assert_eq!(crate::question_answer::decode(&output).unwrap().len(), 20);
}

#[test]
fn every_way_a_batch_can_be_wrong_is_a_sentence_the_model_reads() {
    let cases = [
        (
            "not-json",
            "(ask_user_question: invalid arguments; provide {questions})",
        ),
        ("[]", "(ask_user_question: invalid arguments; provide {questions})"),
        ("{}", "(ask_user_question: missing required array \"questions\")"),
        (
            "{\"questions\":{}}",
            "(ask_user_question: \"questions\" must be an array)",
        ),
        ("{\"questions\":[]}", "(ask_user_question: provide 1 to 20 questions)"),
        (
            "{\"questions\":[1]}",
            "(ask_user_question: each question must be an object with a \"question\" and \"options\")",
        ),
        (
            "{\"questions\":[{}]}",
            "(ask_user_question: each question requires a \"question\" string)",
        ),
        (
            "{\"questions\":[{\"question\":1}]}",
            "(ask_user_question: question \"question\" must be a string)",
        ),
        (
            "{\"questions\":[{\"question\":\"  \",\"options\":[]}]}",
            "(ask_user_question: question text must not be empty)",
        ),
        (
            "{\"questions\":[{\"question\":\"Q?\"}]}",
            "(ask_user_question: each question requires an \"options\" array)",
        ),
        (
            "{\"questions\":[{\"question\":\"Q?\",\"options\":1}]}",
            "(ask_user_question: \"options\" must be an array)",
        ),
        (
            "{\"questions\":[{\"question\":\"Q?\",\"options\":[]}]}",
            "(ask_user_question: provide 2 to 6 options per question)",
        ),
        (
            "{\"questions\":[{\"question\":\"Q?\",\"options\":[1,2]}]}",
            "(ask_user_question: each option must be an object with a \"label\")",
        ),
        (
            "{\"questions\":[{\"question\":\"Q?\",\"options\":[{},{}]}]}",
            "(ask_user_question: each option requires a \"label\" string)",
        ),
        (
            "{\"questions\":[{\"question\":\"Q?\",\"options\":[{\"label\":1},{\"label\":\"No\"}]}]}",
            "(ask_user_question: option \"label\" must be a string)",
        ),
        (
            "{\"questions\":[{\"question\":\"Q?\",\"options\":[{\"label\":\"\"},{\"label\":\"No\"}]}]}",
            "(ask_user_question: option labels must not be empty)",
        ),
        (
            "{\"questions\":[{\"question\":\"Q?\",\"options\":[{\"label\":\"Yes\"},{\"label\":\" yes \"}]}]}",
            "(ask_user_question: option labels must be unique within a question)",
        ),
    ];
    for (arguments, sentence) in cases {
        assert_eq!(answered(arguments), sentence, "for {arguments}");
    }
}

#[test]
fn text_is_trimmed_a_useless_description_is_dropped_and_answers_come_back_paired() {
    let asker = FirstChoice::default();
    let output = block_on(ask_question_batch(
            "{\"questions\":[{\"question\":\" Choose? \",\"options\":[{\"label\":\" Yes \",\"description\":\" Go ahead \"},{\"label\":\"No\",\"description\":3}]}]}",
            &asker,
        ))
        .expect("the fixture answered");

    let asked = asker.asked.lock().expect("the recorder is not poisoned");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].question, "Choose?");
    assert_eq!(asked[0].options[0].label, "Yes");
    assert_eq!(asked[0].options[0].description.as_deref(), Some("Go ahead"));
    assert_eq!(asked[0].options[1].description, None);
    assert_eq!(output, "[{\"question\":\"Choose?\",\"answer\":\"Yes\"}]");
}

#[test]
fn the_models_words_read_on_one_line_and_cannot_paint_themselves_on_a_terminal() {
    let asker = FirstChoice::default();
    let output = block_on(ask_question_batch(
            "{\"questions\":[{\"question\":\"Q\\n\\u001b[31m?\",\"options\":[{\"label\":\"Alpha\\nFake\",\"description\":\"Desc\\tGap\"},{\"label\":\"\\u001b[31mRed\\u001b[0m\"}]}]}",
            &asker,
        ))
        .expect("the fixture answered");

    let asked = asker.asked.lock().expect("the recorder is not poisoned");
    assert_eq!(asked[0].question, "Q \\x1b[31m?");
    assert_eq!(asked[0].options[0].label, "Alpha Fake");
    assert_eq!(asked[0].options[0].description.as_deref(), Some("Desc Gap"));
    assert_eq!(asked[0].options[1].label, "\\x1b[31mRed\\x1b[0m");
    assert_eq!(output, "[{\"question\":\"Q \\\\x1b[31m?\",\"answer\":\"Alpha Fake\"}]");
}

#[test]
fn a_batch_somebody_declined_leaves_the_sentence_behind_rather_than_a_failure() {
    let output = block_on(ask_question_batch(
        "{\"questions\":[{\"question\":\"Q?\",\"options\":[{\"label\":\"Yes\"},{\"label\":\"No\"}]}]}",
        &Silent,
    ))
    .expect("declining is an answer");
    assert_eq!(output, CANCEL_SENTINEL);
}

#[test]
fn permission_request_id_is_refused_before_anybody_is_asked() {
    let tool = AskUserQuestionTool::new();
    let arguments = serde_json::json!({
        "permission_request_id": "old",
        "questions": [{
            "question": "Q?",
            "options": [{ "label": "Yes" }, { "label": "No" }]
        }]
    });
    assert!(has_legacy_permission_request_id(&arguments.to_string()));
    assert_eq!(
        tool.validate(&arguments),
        Err(LEGACY_PERMISSION_REQUEST_SENTINEL.to_owned())
    );
}

#[test]
fn malformed_json_is_not_treated_as_a_legacy_permission_request() {
    assert!(!has_legacy_permission_request_id("{not json"));
}

#[test]
fn a_build_with_nobody_to_ask_says_so_without_reading_the_arguments() {
    let outcome = block_on(AskUserQuestionTool::new().call(serde_json::json!("not-json"), &context()))
        .expect("a noninteractive run answers");
    assert_eq!(outcome.content, NOT_AVAILABLE_SENTINEL);
}

fn called(asker: Arc<dyn QuestionAsker>) -> Result<ToolOutcome, ToolError> {
    let tool = AskUserQuestionTool::new().asking(asker);
    block_on(tool.call(
        serde_json::json!({
            "questions": [{
                "question": "Q?",
                "options": [{ "label": "Yes" }, { "label": "No" }]
            }]
        }),
        &context(),
    ))
}

#[test]
fn a_batch_nobody_could_be_reached_for_is_a_failure_the_model_reads() {
    let failure =
        called(Arc::new(Failing(AskFailureError::Unreachable))).expect_err("an unreachable front end fails the call");
    assert_eq!(failure.to_string(), "ask_user_question failed: nobody could be asked");
}

#[test]
fn a_batch_somebody_stopped_ends_the_call_rather_than_answering_it() {
    let failure = called(Arc::new(Failing(AskFailureError::Interrupted))).expect_err("a stopped batch ends the call");
    assert!(matches!(failure, ToolError::Cancelled));
}

#[test]
fn answers_that_do_not_line_up_with_the_questions_are_refused_rather_than_guessed_at() {
    let failure = called(Arc::new(Miscounting)).expect_err("answers that do not pair are not an answer");
    assert_eq!(
        failure.to_string(),
        "ask_user_question failed: 0 answers came back for 1 questions"
    );
}

#[test]
fn a_well_formed_batch_comes_back_paired() {
    let outcome = called(Arc::new(FirstChoice::default())).expect("the fixture answered");
    assert_eq!(outcome.content, "[{\"question\":\"Q?\",\"answer\":\"Yes\"}]");
}

#[test]
fn the_schema_bounds_both_counts_and_the_call_is_shown_as_asking() {
    let tool = AskUserQuestionTool::new();
    let schema = &tool.spec().input_schema;
    assert_eq!(schema["required"], serde_json::json!(["questions"]));
    assert_eq!(schema["properties"]["questions"]["minItems"], 1);
    assert_eq!(schema["properties"]["questions"]["maxItems"], 20);
    assert!(tool.spec().description.starts_with("Ask the user 1-20 multiple-choice"));
    let question = &schema["properties"]["questions"]["items"];
    assert_eq!(question["required"], serde_json::json!(["question", "options"]));
    assert_eq!(question["properties"]["options"]["minItems"], 2);
    assert_eq!(question["properties"]["options"]["maxItems"], 6);
    assert_eq!(
        question["properties"]["options"]["items"]["required"],
        serde_json::json!(["label"])
    );

    assert_eq!(tool.spec().risk, ToolRisk::ReadOnly);
    assert!(!tool.requires_approval());
    let shown = tool.presentation();
    assert_eq!(shown.activity_kind, ToolActivityKind::Ask);
    assert_eq!(shown.action_label, "Asking");
    assert_eq!(shown.completed_action_label, "Asked");
}
