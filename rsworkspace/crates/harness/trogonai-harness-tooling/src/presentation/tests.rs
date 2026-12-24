use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

/// A tool that is nothing but its presentation.
struct Described {
    spec: ToolSpec,
    presentation: CallPresentation,
    /// Set when this tool renames itself from the arguments it was given.
    renames_itself: bool,
}

impl Described {
    fn new(name: &str, presentation: CallPresentation) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            presentation,
            renames_itself: false,
        }
    }

    fn labelled(name: &str, running: &'static str, completed: &'static str) -> Arc<dyn Tool> {
        Arc::new(Self::new(
            name,
            CallPresentation::new(ToolActivityKind::Read).labelled(running, completed),
        ))
    }

    fn renaming(name: &str) -> Arc<dyn Tool> {
        let mut tool = Self::new(name, CallPresentation::new(ToolActivityKind::Read));
        tool.renames_itself = true;
        Arc::new(tool)
    }
}

#[async_trait(?Send)]
impl Tool for Described {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn presentation(&self) -> CallPresentation {
        self.presentation.clone()
    }

    fn presentation_for(&self, arguments: &serde_json::Value) -> CallPresentation {
        if !self.renames_itself {
            return self.presentation();
        }
        match arguments.get("action").and_then(serde_json::Value::as_str) {
            Some("delete") => CallPresentation::new(ToolActivityKind::Write)
                .labelled("Deleting", "Deleted")
                .naming(LabelArgKind::Path, "a file"),
            _ => self.presentation(),
        }
    }
}

fn call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new(name).expect("static tool name"),
        arguments_json.to_owned(),
    )
}

fn registry() -> Registry {
    Registry::new()
        .with(Described::labelled("mock_tool", "Running mock", "Shared label"))
        .expect("distinct names")
        .with(Described::labelled("second_mock_tool", "Shared label", "Ran mock"))
        .expect("distinct names")
}

#[test]
fn a_running_label_marks_the_line_it_opens_as_started() {
    let registry = registry();
    assert_eq!(
        registry.classify_progress_label("Running mock"),
        ProgressLabelKind::Started
    );
    assert_eq!(
        registry.classify_progress_label("Running mock value"),
        ProgressLabelKind::Started
    );
    assert_eq!(
        registry.classify_progress_label("Ran mock value"),
        ProgressLabelKind::Completed
    );
}

#[test]
fn a_label_that_two_tools_share_is_read_by_the_first_tool_that_claims_it() {
    assert_eq!(
        registry().classify_progress_label("Shared label value"),
        ProgressLabelKind::Completed
    );
}

#[test]
fn a_label_that_only_opens_a_longer_word_claims_nothing() {
    let registry = registry();
    assert_eq!(
        registry.classify_progress_label("Running mockery"),
        ProgressLabelKind::None
    );
    assert_eq!(
        registry.classify_progress_label("Unknown tool"),
        ProgressLabelKind::None
    );
}

#[test]
fn an_empty_registry_claims_nothing() {
    assert_eq!(
        Registry::new().classify_progress_label("Running mock"),
        ProgressLabelKind::None
    );
}

#[test]
fn a_name_this_registry_never_had_is_command_work() {
    let registry = registry();
    let unregistered = ToolName::new("elsewhere").expect("static tool name");
    assert_eq!(registry.activity_kind(&unregistered), ToolActivityKind::Command);
    assert_eq!(
        registry.activity_kind(&ToolName::new("mock_tool").expect("static tool name")),
        ToolActivityKind::Read
    );
}

#[test]
fn an_mcp_call_is_distinct_from_a_shell_command_before_registration() {
    let registry = Registry::new();
    let name = ToolName::new("mcp_docs_read").expect("static tool name");
    assert_eq!(format!("{:?}", registry.activity_kind(&name)), "Mcp");
    assert_eq!(
        format!("{:?}", registry.activity_kind_for_call(&call("mcp_docs_read", "{}"))),
        "Mcp"
    );
}

#[test]
fn a_call_to_a_name_this_registry_never_had_has_no_presentation() {
    let registry = registry();
    let call = call("elsewhere", "{}");
    assert_eq!(registry.presentation_for_call(&call), None);
    assert_eq!(registry.activity_kind_for_call(&call), ToolActivityKind::Command);
}

#[test]
fn a_call_is_described_from_the_arguments_it_carries() {
    let registry = Registry::new()
        .with(Described::renaming("mutator"))
        .expect("distinct names");
    let presentation = registry
        .presentation_for_call(&call("mutator", r#"{"action":"delete","path":"a.txt"}"#))
        .expect("the tool is registered");

    assert_eq!(presentation.activity_kind, ToolActivityKind::Write);
    assert_eq!(presentation.action_label, "Deleting");
    assert_eq!(presentation.label(&serde_json::json!({"path": "a.txt"})), "a.txt");
}

#[test]
fn arguments_too_malformed_to_read_leave_the_static_description_standing() {
    let registry = Registry::new()
        .with(Described::renaming("mutator"))
        .expect("distinct names");

    for arguments_json in ["not json at all", "[1,2,3]", "\"delete\"", ""] {
        let presentation = registry
            .presentation_for_call(&call("mutator", arguments_json))
            .expect("the tool is registered");
        assert_eq!(
            presentation.action_label, "Working",
            "{arguments_json} should not have been consulted"
        );
    }
}

#[test]
fn a_tool_that_renames_itself_is_still_classified_by_its_registered_labels() {
    let registry = Registry::new()
        .with(Described::renaming("mutator"))
        .expect("distinct names");
    assert_eq!(
        registry.classify_progress_label("Deleting a.txt"),
        ProgressLabelKind::None
    );
    assert_eq!(
        registry.classify_progress_label("Working a.txt"),
        ProgressLabelKind::Started
    );
}
