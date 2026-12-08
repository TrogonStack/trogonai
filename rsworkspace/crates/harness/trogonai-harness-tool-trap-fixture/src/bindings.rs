wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/workspace-read-tool",
    generate_all,
});

use exports::trogonstack::trogonai_tool::tool::Guest;
use trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
use trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, CallRequest, Definition, LabelArgKind, Outcome, PermissionTarget,
    Presentation, Risk, WorkspaceError, WorkspacePath,
};
use trogonstack::trogonai_tool::workspace_read;

use crate::constants::{READ_FILE, READ_SCHEMA};
use serde_json::Value;

pub struct Component;

impl Guest for Component {
    fn describe() -> Definition {
        Definition {
            name: READ_FILE.to_owned(),
            description: "Read a UTF-8 file under a host-admitted workspace root".to_owned(),
            input_schema_json: READ_SCHEMA.to_owned(),
            risk: Risk::ReadOnly,
            approval_policy: ApprovalPolicy::Standard,
            permission_target: PermissionTarget::PathExisting,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: None,
            advertised: false,
            guidance: None,
            presentation: Presentation {
                activity: ActivityKind::Read,
                action_label: "Reading".to_owned(),
                completed_action_label: "Read".to_owned(),
                label_arg_kind: LabelArgKind::Path,
                label_arg_default: "a file".to_owned(),
            },
            file_mutation: None,
        }
    }

    async fn call(context: Invocation, authority: ToolAuthority, request: CallRequest) -> Result<Outcome, CallError> {
        if !authority.valid() {
            return Err(CallError::Denied("tool authority was already consumed".to_owned()));
        }
        if authority.tool().value != READ_FILE || request.name != READ_FILE {
            return Err(CallError::Unsupported(format!(
                "this component only implements `{READ_FILE}`"
            )));
        }
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }

        let path = path_argument(&request.input_json)?;
        let workspace_id = context
            .info()
            .workspaces
            .first()
            .map(|workspace| workspace.value.clone())
            .ok_or_else(|| CallError::Failed("no workspace was admitted".to_owned()))?;

        let file = workspace_read::open(WorkspacePath {
            workspace_id,
            relative_path: path.clone(),
        })
        .await
        .map_err(map_workspace_error)?;
        file.metadata().await.map_err(map_workspace_error)?;
        let bytes = file.read(0, 1).await.map_err(map_workspace_error)?;
        if bytes.len() != 1 {
            return Err(CallError::Failed("fixture requires one readable byte".into()));
        }
        // Leave the host resource owned by the Store when the guest traps.
        core::mem::forget(file);
        ordinary_trap()
    }
}

#[cfg_attr(
    not(target_arch = "wasm32"),
    expect(
        clippy::panic,
        reason = "the fixture only runs as a Wasm component, where it traps instead; a native call is a test setup error"
    )
)]
fn ordinary_trap() -> ! {
    #[cfg(target_arch = "wasm32")]
    core::arch::wasm32::unreachable();
    #[cfg(not(target_arch = "wasm32"))]
    panic!("test fixture is only invoked as a Wasm component");
}

fn path_argument(input_json: &str) -> Result<String, CallError> {
    let value: Value =
        serde_json::from_str(input_json).map_err(|error| CallError::InvalidArguments(error.to_string()))?;
    value
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| CallError::InvalidArguments("missing path".to_owned()))
}

fn map_workspace_error(error: WorkspaceError) -> CallError {
    match error {
        WorkspaceError::NotFound => CallError::Failed("file was not found".to_owned()),
        WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot => {
            CallError::Denied("path is outside the admitted workspace".to_owned())
        }
        WorkspaceError::WrongKind => CallError::Failed("path is not a regular file".to_owned()),
        WorkspaceError::Conflict => CallError::Failed("file changed while it was being read".to_owned()),
        WorkspaceError::LimitExceeded => CallError::Failed("file exceeds the host read ceiling".to_owned()),
        WorkspaceError::Cancelled => CallError::Cancelled,
        other => CallError::Failed(format!("workspace read failed: {other:?}")),
    }
}

export!(Component);
