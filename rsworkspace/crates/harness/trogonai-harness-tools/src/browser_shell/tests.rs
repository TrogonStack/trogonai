use std::path::PathBuf;
use std::sync::Mutex;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: None,
        tool_result_store: None,
    }
}

#[derive(Debug, Default)]
struct Recorder {
    commands: Mutex<Vec<CapturedCommand>>,
}

#[async_trait]
impl CapturedCommands for Recorder {
    async fn execute(&self, command: CapturedCommand) -> Result<ToolOutcome, ToolError> {
        let printed = command.command.as_str().to_owned();
        self.commands
            .lock()
            .expect("nothing else holds the recorder")
            .push(command);
        Ok(ToolOutcome::text(printed))
    }
}

fn refusal(arguments: Value) -> String {
    let tool = BrowserWorkspaceShell::new(Arc::new(Recorder::default()));
    block_on(tool.call(arguments, &context()))
        .expect_err("the workspace cannot run that")
        .to_string()
}

#[test]
fn browser_shell_executes_only_the_admitted_workspace_command() {
    let recorder = Arc::new(Recorder::default());
    let tool = BrowserWorkspaceShell::new(recorder.clone());
    use trogonai_harness_permissions::command_effect::TargetOs;
    use trogonai_harness_tooling::command_admission::{CommandContext, ShellAuthorizationSource};
    let mut request = CommandContext::new("pwd", "/work", false, TargetOs::Linux);
    let bind = |request: &CommandContext| {
        tool.with_execution_authority(&CommandExecutionAuthority::ShellAllowed {
            fingerprint: AdmissionFingerprint::new(request),
            source: ShellAuthorizationSource::InteractiveOnce,
        })
    };
    let args = json!({"action":"run","command":"pwd"});
    assert!(block_on(tool.call(args.clone(), &context())).is_err());
    assert!(bind(&request).is_none());
    request.environment = trogonai_harness_contracts::CommandEnvironment::WorkspaceClean;
    assert!(
        tool.with_execution_authority(&CommandExecutionAuthority::DirectOnly(AdmissionFingerprint::new(
            &request
        )))
        .is_none()
    );
    request.background = true;
    assert!(bind(&request).is_none());
    request.background = false;
    request.execution_mode = CommandExecutionMode::Tty;
    assert!(bind(&request).is_none());
    request.execution_mode = CommandExecutionMode::Captured;
    let tool = bind(&request).expect("the browser shell accepts clean captured commands");
    let mut other = context();
    other.workspace_roots = vec!["/other".into()];
    assert!(block_on(tool.call(args, &other)).is_err());
    assert!(block_on(tool.call(json!({"action":"run","command":"ls"}), &context())).is_err());
    let outcome = block_on(tool.call(json!({ "action": "run", "command": "pwd" }), &context()))
        .expect("a workspace command runs");
    assert_eq!(outcome.content, "pwd");
    let commands = recorder.commands.lock().expect("the recorder");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].cwd, PathBuf::from("/work"));
    assert_eq!(commands[0].profile, None);
    assert_eq!(tool.captured_command_host(), CapturedCommandHost::WorkspaceClean);
    assert!(tool.uses_command_authority(&json!({ "action": "run" })));
}

#[test]
fn only_completion_run_input_is_accepted() {
    assert!(refusal(json!({ "command": "pwd" })).contains("requires string field action"));
    assert!(refusal(json!({ "action": "wait", "session_id": "x" })).contains("browser shell action must be run"));
    assert!(refusal(json!({ "action": "run" })).contains("requires string field command"));
    assert!(refusal(json!({ "action": "run", "command": 7 })).contains("field command must be a string"));
    assert!(
        refusal(json!({ "action": "run", "command": "pwd", "cwd": "/tmp" }))
            .contains("accepts only action and command")
    );
    assert!(
        refusal(json!({ "action": "run", "command": "pwd", "profile": "clean" }))
            .contains("accepts only action and command")
    );
    assert!(
        refusal(json!({ "action": "run", "command": "x".repeat(MAX_COMMAND_BYTES + 1) }))
            .contains("field command exceeds 65536 bytes")
    );
}

#[test]
fn what_the_model_is_told_is_two_fields_and_one_action() {
    let tool = BrowserWorkspaceShell::new(Arc::new(Recorder::default()));
    let schema = &tool.spec().input_schema;
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("the schema describes fields");
    assert_eq!(properties.len(), 2);
    assert_eq!(properties["action"]["enum"], json!(["run"]));
    assert_eq!(properties["command"]["maxLength"], json!(MAX_COMMAND_BYTES));
    assert_eq!(schema["required"], json!(["action", "command"]));
    assert_eq!(schema["additionalProperties"], json!(false));
    assert!(tool.spec().description.contains("clean root-fixed"));
    assert!(tool.spec().description.contains("shell is the workspace interface"));
}
