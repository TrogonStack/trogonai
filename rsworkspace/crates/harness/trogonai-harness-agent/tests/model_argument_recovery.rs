//! Recover unambiguous model arguments without broadening execution authority.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_agent::question_tool::{QuestionBatchError, parse_question_batch};
use trogonai_harness_agent::vision::{VisionProvider, VisionRequest, VisionTool, parse_vision_request};
use trogonai_harness_contracts::{PermissionMode, Tool, ToolContext, ToolError, ToolOutcome};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tools::shell;
use trogonai_harness_types::{SessionId, ToolCallId};

fn questions() -> Value {
    json!([{"question":" Choose? ","options":[{"label":" Yes "},{"label":"No"}]}])
}

#[test]
fn a_question_array_encoded_as_json_text_keeps_the_same_validated_batch() {
    let batch = questions();
    let plain = parse_question_batch(&json!({"questions":batch}).to_string()).unwrap();
    let encoded = parse_question_batch(&json!({"questions":batch.to_string()}).to_string())
        .expect("one level of JSON text names the same batch");
    assert_eq!(encoded, plain);
}

#[test]
fn encoded_questions_keep_the_existing_count_shape_and_terminal_safety_rules() {
    for value in [json!({}), json!(null), json!("[]"), json!(42)] {
        assert_eq!(
            parse_question_batch(&json!({"questions":value.to_string()}).to_string()),
            Err(QuestionBatchError::QuestionsNotArray)
        );
    }
    assert_eq!(
        parse_question_batch(&json!({"questions":"["}).to_string()),
        Err(QuestionBatchError::QuestionsNotArray)
    );
    let too_many = vec![questions()[0].clone(); 21];
    assert_eq!(
        parse_question_batch(&json!({"questions":serde_json::to_string(&too_many).unwrap()}).to_string()),
        Err(QuestionBatchError::QuestionCount)
    );
    let one_option = json!([{"question":"Choose?","options":[{"label":"A"}]}]);
    assert_eq!(
        parse_question_batch(&json!({"questions":one_option.to_string()}).to_string()),
        Err(QuestionBatchError::OptionCount)
    );
    let unsafe_text = json!([{"question":"\u{1b}[31mChoose?","options":[{"label":"A"},{"label":"B"}]}]);
    let parsed = parse_question_batch(&json!({"questions":unsafe_text.to_string()}).to_string())
        .expect("encoded questions use ordinary display validation");
    assert!(!parsed[0].question.contains('\u{1b}'));
}

#[test]
fn an_unused_vision_source_does_not_change_the_meaningful_source() {
    for unused in [Value::Null, json!([])] {
        let paths = parse_vision_request(&json!({"paths":["shot.png"],"image_ids":unused,"focus":"read"}).to_string())
            .expect("unused ids do not name another authority");
        assert_eq!(paths.paths().unwrap(), ["shot.png"]);
        let ids = parse_vision_request(&json!({"image_ids":[2],"paths":unused,"focus":"read"}).to_string())
            .expect("unused paths do not name another authority");
        assert_eq!(ids.image_ids().unwrap(), [2]);
    }
}

#[derive(Default)]
struct RecordedVision(Mutex<Vec<VisionRequest>>);

#[async_trait]
impl VisionProvider for RecordedVision {
    async fn describe(&self, request: &VisionRequest, _: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.0.lock().unwrap().push(request.clone());
        Ok(ToolOutcome::text("admitted image"))
    }
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("argument-recovery").unwrap(),
        call_id: ToolCallId::new("vision-call").unwrap(),
        mode: PermissionMode::Auto,
        workspace_roots: vec!["/workspace".into()],
        home: None,
        tool_result_store: None,
    }
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the correction text shown to the model, and that it leaks no caller input, is the contract under test"
    )
)]
fn invalid_vision_sources_return_safe_correction_before_the_provider_runs() {
    let provider = Arc::new(RecordedVision::default());
    let tool = VisionTool::new().describing_with(provider.clone());
    for args in [
        json!({"paths":["private-shot.png"],"image_ids":[2],"focus":"secret focus"}),
        json!({"paths":[],"image_ids":null,"focus":"secret focus"}),
        json!({"paths":["shot.png"],"image_ids":false,"focus":"secret focus"}),
        json!({"paths":["shot.png"],"image_ids":null,"extra":true,"focus":"secret focus"}),
    ] {
        let error = block_on(tool.call(args, &context())).unwrap_err().to_string();
        assert!(error.contains("vision arguments are invalid"));
        assert!(!error.contains("private-shot") && !error.contains("secret focus"));
        assert!(
            error.contains("Send focus") || error.contains("List at least one image"),
            "{error}"
        );
    }
    assert!(provider.0.lock().unwrap().is_empty());
}

#[test]
fn shell_observation_waits_cap_without_changing_commands_or_execution_deadlines() {
    for (args, expected) in [
        (
            json!({"action":"run","command":"sleep 1","yield_time_ms":300001,"timeout_ms":900000}),
            300000,
        ),
        (
            json!({"action":"interact","session_id":"shell-r","yield_time_ms":300001}),
            300000,
        ),
    ] {
        let input = shell::try_decode(&args).expect("an oversized observation wait is bounded");
        assert_eq!(input.yield_time_ms, expected);
        if input.action == shell::Action::Run {
            assert_eq!(input.command.as_deref(), Some("sleep 1"));
            assert_eq!(input.timeout_ms, Some(900000));
        }
    }
    assert!(shell::try_decode(&json!({"action":"run","command":"true","yield_time_ms":4294967296_u64})).is_err());
}

#[test]
fn a_shell_correction_uses_the_same_bounded_wait_and_cannot_execute_itself() {
    let correction: Value = serde_json::from_str(&shell::request_correction(
        &json!({"request":{"action":"run","command":"sleep 1","yield_time_ms":300000,"timeout_ms":900000}}),
        true,
    ))
    .unwrap();
    assert_eq!(correction["error"]["executed"], false);
    let retry = &correction["error"]["retry_with"];
    let admitted = shell::try_decode(retry).expect("the suggested bounded retry is executable");
    assert_eq!(admitted.yield_time_ms, 300000);
    assert_eq!(admitted.timeout_ms, Some(900000));
}
