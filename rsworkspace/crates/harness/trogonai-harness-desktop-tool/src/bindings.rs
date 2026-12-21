wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/desktop-tool",
    generate_all,
});

use exports::trogonstack::trogonai_tool::tool::Guest;
use trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
use trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, CallRequest, Definition, LabelArgKind, Outcome, PermissionTarget,
    Presentation, Risk,
};
use trogonstack::trogonai_tool::url_opener::{self, OpenError};

use crate::constants::{DESCRIPTION, NAME};
use serde_json::Value;

pub struct Component;

impl Guest for Component {
    fn describe() -> Definition {
        Definition {
            name: NAME.to_owned(),
            description: DESCRIPTION.to_owned(),
            input_schema_json: schema(),
            risk: Risk::Reversible,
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
                activity: ActivityKind::Open,
                action_label: "Opening".to_owned(),
                completed_action_label: "Opened".to_owned(),
                label_arg_kind: LabelArgKind::Path,
                label_arg_default: "file".to_owned(),
            },
            file_mutation: None,
        }
    }

    async fn call(context: Invocation, authority: ToolAuthority, request: CallRequest) -> Result<Outcome, CallError> {
        if !authority.valid() {
            return Err(CallError::Denied("tool authority was already consumed".to_owned()));
        }
        if authority.tool().value != NAME || request.name != NAME {
            return Err(CallError::Unsupported(format!(
                "this component only implements `{NAME}`"
            )));
        }
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
        let path = parse_input(&request.input_json)?;

        let opened = url_opener::open(path.clone()).await;
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
        opened.map_err(|error| open_error(error, &path))?;
        Ok(Outcome {
            content: format!("opened {path}"),
            images: Vec::new(),
            is_error: false,
            touched_paths: Vec::new(),
            coverage: None,
            read: None,
            observations: None,
        })
    }
}

fn schema() -> String {
    trogonai_harness_tool_text::OPEN_FILE_SCHEMA.to_owned()
}

fn parse_input(input_json: &str) -> Result<String, CallError> {
    let input: Value =
        serde_json::from_str(input_json).map_err(|error| CallError::InvalidArguments(error.to_string()))?;
    let object = input
        .as_object()
        .ok_or_else(|| CallError::InvalidArguments("arguments must be an object".to_owned()))?;
    if let Some(extra) = object.keys().find(|key| key.as_str() != "path") {
        return Err(CallError::InvalidArguments(format!("unknown argument `{extra}`")));
    }
    object
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| CallError::InvalidArguments("path must be a non-empty string".to_owned()))
}

fn open_error(error: OpenError, path: &str) -> CallError {
    match error {
        OpenError::Unavailable => CallError::Failed("open_file not supported on this OS".to_owned()),
        OpenError::Denied => CallError::Denied("the host refused to open this target".to_owned()),
        OpenError::InvalidUrl => CallError::InvalidArguments(format!(
            "`{path}` is not a path or an http or https URL the host can open"
        )),
        OpenError::Failed => CallError::Failed(format!("failed to open {path}")),
    }
}

export!(Component);
