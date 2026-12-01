use std::path::PathBuf;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;
use crate::vision::request::VisionSource;

/// A provider that keeps what it was asked.
#[derive(Default)]
struct Asked {
    requests: Mutex<Vec<VisionRequest>>,
}

#[async_trait]
impl VisionProvider for Asked {
    async fn describe(&self, request: &VisionRequest, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.requests
            .lock()
            .expect("the recorder is not poisoned")
            .push(request.clone());
        Ok(ToolOutcome::text("evidence"))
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

fn called(tool: &VisionTool, arguments: serde_json::Value) -> Result<ToolOutcome, ToolError> {
    block_on(tool.call(arguments, &context()))
}

#[test]
fn a_call_nobody_can_look_at_says_so_rather_than_failing_silently() {
    let failure = called(
        &VisionTool::new(),
        serde_json::json!({ "image_ids": [1], "focus": "the error text" }),
    )
    .expect_err("a build with no runtime answers");
    assert_eq!(failure.to_string(), NO_VISION_RUNTIME);
}

#[test]
fn arguments_that_are_not_a_request_are_refused_before_the_runtime_is_looked_for() {
    let asked = Arc::new(Asked::default());
    let tool = VisionTool::new().describing_with(Arc::clone(&asked) as Arc<dyn VisionProvider>);
    let failure =
        called(&tool, serde_json::json!({ "focus": "" })).expect_err("a request with no source is not a request");
    assert_eq!(
        failure.to_string(),
        "vision arguments are invalid: InvalidVisionRequest. Send focus and exactly one of paths or image_ids, each a list."
    );
    assert!(asked.requests.lock().expect("the recorder is not poisoned").is_empty());
}

#[test]
fn a_blank_focus_is_named_by_the_contract_spelling() {
    let failure = called(
        &VisionTool::new(),
        serde_json::json!({ "paths": ["/w/shot.png"], "focus": "   " }),
    )
    .expect_err("a blank focus is not a focus");
    assert_eq!(
        failure.to_string(),
        "vision arguments are invalid: EmptyFocus. Say what to look for in focus."
    );
}

#[test]
fn a_well_formed_call_reaches_the_provider_as_it_was_read() {
    let asked = Arc::new(Asked::default());
    let tool = VisionTool::new().describing_with(Arc::clone(&asked) as Arc<dyn VisionProvider>);
    let outcome = called(
        &tool,
        serde_json::json!({ "image_ids": [2, 7], "focus": "the button label" }),
    )
    .expect("the provider answered");
    assert_eq!(outcome.content, "evidence");
    let seen = asked.requests.lock().expect("the recorder is not poisoned");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].source, VisionSource::ImageIds(vec![2, 7]));
    assert_eq!(seen[0].focus, "the button label");
}

#[test]
fn a_call_naming_paths_reaches_the_provider_naming_paths() {
    let asked = Arc::new(Asked::default());
    let tool = VisionTool::new().describing_with(Arc::clone(&asked) as Arc<dyn VisionProvider>);
    called(
        &tool,
        serde_json::json!({ "paths": ["shot.png"], "focus": "the toolbar" }),
    )
    .expect("the provider answered");
    let seen = asked.requests.lock().expect("the recorder is not poisoned");
    assert_eq!(seen[0].source, VisionSource::Paths(vec!["shot.png".to_owned()]));
}

#[test]
fn the_model_is_never_invited_to_call_it_and_no_rule_may_settle_one() {
    let tool = VisionTool::new();
    assert!(!tool.is_advertised());
    assert_eq!(tool.approval_policy(), ApprovalPolicy::AskOnly);
    assert!(tool.requires_approval());
    assert!(!tool.runs_in_parallel());
    let shown = tool.presentation();
    assert_eq!(shown.activity_kind, ToolActivityKind::Read);
    assert_eq!(shown.action_label, "Inspecting");
    assert_eq!(shown.completed_action_label, "Inspected");
    assert_eq!(shown.label_arg_default, "images");
    assert_eq!(tool.spec().risk, ToolRisk::ReadOnly);
    assert_eq!(tool.spec().name.as_str(), "vision");
}

#[test]
fn the_schema_offers_two_sources_and_takes_exactly_one_of_them_with_a_focus() {
    let tool = VisionTool::new();
    let schema = &tool.spec().input_schema;
    assert_eq!(schema["required"], serde_json::json!(["focus"]));
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    assert_eq!(schema["minProperties"], serde_json::json!(2));
    assert_eq!(schema["maxProperties"], serde_json::json!(2));
    assert_eq!(
        schema["properties"]["image_ids"]["items"]["type"],
        serde_json::json!("integer")
    );
    assert_eq!(
        schema["properties"]["paths"]["items"]["type"],
        serde_json::json!("string")
    );
    assert_eq!(schema["properties"]["focus"]["minLength"], serde_json::json!(1));
}
