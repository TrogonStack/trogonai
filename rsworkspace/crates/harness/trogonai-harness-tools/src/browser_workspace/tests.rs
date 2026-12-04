use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::json;
use trogonai_harness_contracts::{Tool, ToolError, ToolOutcome};
use trogonai_harness_terminal::limits::MAX_COMMAND_BYTES;
use trogonai_harness_types::ToolName;

use super::*;
use crate::terminal::CapturedCommand;

#[derive(Debug, Default)]
struct Recorder {
    commands: Mutex<Vec<CapturedCommand>>,
}

#[async_trait]
impl CapturedCommands for Recorder {
    async fn execute(&self, command: CapturedCommand) -> Result<ToolOutcome, ToolError> {
        self.commands
            .lock()
            .expect("nothing else holds the recorder")
            .push(command);
        Ok(ToolOutcome::text("ok"))
    }
}

#[test]
fn a_browser_workspace_projects_exactly_one_completion_only_shell() {
    let present = ToolBuild::BrowserWorkspace(Some(Arc::new(Recorder::default())));
    let registry = present.registry();
    assert_eq!(registry.len(), 1);
    assert!(
        registry
            .get(&ToolName::new("shell".to_owned()).expect("a name a tool may have"))
            .is_some()
    );
    assert_eq!(present.read_only_tools(), ReadOnlyTools::none());

    let absent = ToolBuild::BrowserWorkspace(None);
    assert!(absent.registry().is_empty());

    let native = ToolBuild::Native {
        managed_skills_dir: PathBuf::from("/skills"),
    };
    assert_eq!(native.registry().len(), builtin_registry("/skills").len());
    assert_eq!(native.read_only_tools(), read_only_tools());
}

#[test]
fn browser_model_context_refuses_unavailable_network_workarounds() {
    assert!(
        MODEL_CONTEXT.contains("Public web fetch, web search, and general outbound network access are unavailable")
    );
    assert!(MODEL_CONTEXT.contains("Do not attempt curl, wget"));
    assert!(MODEL_CONTEXT.contains("locally installed trogonai provides the full tool suite"));
}

#[test]
fn what_the_model_is_told_is_two_fields_and_one_action() {
    let tool = BrowserWorkspaceShell::new(Arc::new(Recorder::default()));
    let schema = &tool.spec().input_schema;
    let properties = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .expect("the schema describes fields");
    assert_eq!(properties.len(), 2);
    assert_eq!(properties["action"]["enum"], json!(["run"]));
    assert_eq!(properties["command"]["maxLength"], json!(MAX_COMMAND_BYTES));
    assert_eq!(schema["required"], json!(["action", "command"]));
    assert_eq!(schema["additionalProperties"], json!(false));
    assert!(tool.spec().description.contains("clean root-fixed"));
    assert!(tool.spec().description.contains("shell is the workspace interface"));
}
