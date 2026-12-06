//! The `mcp_features` tool: everything an MCP server publishes besides tools.
//!
//! The reading is strict on purpose. An unknown field is refused rather than
//! ignored, and `arguments` and `context` are each refused outright for the
//! actions they mean nothing to, because a model that put a prompt's arguments
//! on a `resource_read` has misunderstood the call and silently dropping them
//! would hide that. Both are also bounded, in count and in bytes, since their
//! contents come from the model and travel on to a server.
//!
//! A server that stops to ask a question mid-call is not a failure of the call,
//! but there is nobody to put the question to from inside a tool, so it comes
//! back as one fixed body that whoever is running the turn recognises.

use trogonai_harness_contracts::{ExecutionFailure, ToolError, ToolOutcome};
use trogonai_harness_mcp::runtime::{
    FeatureAction, FeatureArgument, FeatureCallError, FeatureRequest, McpFeatureCaller,
};

use serde_json::{Map, Value};
/// The runtime these calls reach, re-exported so a crate that ships the tool
/// can name what it hands it without depending on the MCP crate itself.
pub use trogonai_harness_mcp::runtime::McpFeatureCaller as FeatureCaller;
use trogonai_harness_types::ToolName;

mod constants;
pub use constants::{INPUT_REQUIRED_FAILURE, MCP_FEATURES, MCP_FEATURES_RISK};
use constants::{KNOWN_FIELDS, MAX_ARGUMENTS_JSON_BYTES, MAX_CONTEXT_ARGUMENTS, MAX_CONTEXT_BYTES};

/// Reports whether a failure body is the one a waiting server produces.
#[must_use]
pub fn is_input_required_failure(body: &str) -> bool {
    body == INPUT_REQUIRED_FAILURE
}

/// One argument already settled, owned by the call that read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedFeatureArgument {
    /// What the argument is called.
    pub name: String,
    /// What it has been set to.
    pub value: String,
}

/// A read `mcp_features` call, holding the text its request points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpFeaturesInput {
    /// What is being asked for.
    pub action: FeatureAction,
    /// Which server is being asked.
    pub server_name: String,
    /// The resource URI or prompt name the action is about.
    pub identity: String,
    /// The argument being completed, for a completion action.
    pub argument_name: String,
    /// What has been typed so far, for a completion action.
    pub value: String,
    /// The arguments to render a prompt with, as a JSON object.
    pub arguments_json: String,
    /// The arguments already settled, for a completion action.
    pub context_arguments: Vec<OwnedFeatureArgument>,
}

impl McpFeaturesInput {
    /// Lends the request out for as long as it takes to make the call.
    ///
    /// A request borrows every string on it, and the settled arguments have to
    /// be borrowed as a slice that outlives the call, so the borrowing happens
    /// around the call rather than being handed back.
    pub fn with_request<Answer>(&self, make_call: impl FnOnce(FeatureRequest<'_>) -> Answer) -> Answer {
        let context: Vec<FeatureArgument<'_>> = self
            .context_arguments
            .iter()
            .map(|argument| FeatureArgument {
                name: &argument.name,
                value: &argument.value,
            })
            .collect();
        make_call(FeatureRequest {
            action: self.action,
            server_name: &self.server_name,
            identity: &self.identity,
            argument_name: &self.argument_name,
            value: &self.value,
            arguments_json: &self.arguments_json,
            context_arguments: &context,
        })
    }
}

/// What a turn has behind `mcp_features`.
#[derive(Clone, Copy)]
pub enum FeatureSupport<'support> {
    /// There is no MCP runtime.
    NoRuntime,
    /// There is one, and it does not serve resources or prompts.
    Unsupported,
    /// There is one, and this is it.
    Available(&'support dyn McpFeatureCaller),
}

impl std::fmt::Debug for FeatureSupport<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoRuntime => "FeatureSupport::NoRuntime",
            Self::Unsupported => "FeatureSupport::Unsupported",
            Self::Available(_) => "FeatureSupport::Available",
        })
    }
}

/// Reads an `mcp_features` call.
///
/// # Errors
///
/// Returns [`ToolError::InvalidArguments`] when the arguments are not an object,
/// carry a field this tool does not read, name no action or an action that does
/// not exist, name no server or feature, or carry a prompt's arguments or a
/// completion's context that are malformed or too large.
pub fn decode(arguments: &Value) -> Result<McpFeaturesInput, ToolError> {
    let Some(object) = arguments.as_object() else {
        return Err(refused("Invalid mcp_features arguments."));
    };
    if object.keys().any(|name| !KNOWN_FIELDS.contains(&name.as_str())) {
        return Err(refused("mcp_features received an unknown argument field."));
    }

    let action_text = string_field(object, "action").ok_or_else(|| refused("mcp_features requires an action."))?;
    let action = parse_action(action_text).ok_or_else(|| refused("mcp_features action is not supported."))?;

    let server_name = string_field(object, "server")
        .filter(|name| !name.is_empty())
        .ok_or_else(|| refused("mcp_features requires a stable server name."))?;

    let identity = match action {
        FeatureAction::ResourceList | FeatureAction::ResourceTemplates | FeatureAction::PromptList => "",
        FeatureAction::ResourceRead => {
            string_field(object, "uri").ok_or_else(|| refused("resource_read requires uri."))?
        }
        FeatureAction::ResourceComplete => {
            string_field(object, "uri_template").ok_or_else(|| refused("resource_complete requires uri_template."))?
        }
        FeatureAction::PromptGet | FeatureAction::PromptComplete => {
            string_field(object, "prompt").ok_or_else(|| refused("prompt actions require prompt."))?
        }
    };
    if needs_identity(action) && identity.is_empty() {
        return Err(refused("mcp_features requires a stable feature identity."));
    }

    let argument_name = if completes(action) {
        string_field(object, "argument")
            .filter(|argument| !argument.is_empty())
            .ok_or_else(|| refused("completion actions require argument."))?
    } else {
        ""
    };

    let value = string_field(object, "value").unwrap_or_default();

    let arguments_json =
        arguments_json(object, action).ok_or_else(|| refused("mcp_features arguments are invalid or too large."))?;
    let context_arguments = context_arguments(object, action)
        .ok_or_else(|| refused("mcp_features completion context is invalid or too large."))?;

    Ok(McpFeaturesInput {
        action,
        server_name: server_name.to_owned(),
        identity: identity.to_owned(),
        argument_name: argument_name.to_owned(),
        value: value.to_owned(),
        arguments_json,
        context_arguments,
    })
}

/// Asks the server what the call was about.
///
/// # Errors
///
/// Returns [`ToolError::Failed`] when there is no runtime behind the call, when
/// the runtime does not serve resources and prompts, when the server stopped to
/// ask a question nobody here can answer, and when the call failed, in which case
/// the failure body is the shared execution-failure JSON.
pub fn run(support: FeatureSupport<'_>, input: &McpFeaturesInput) -> Result<ToolOutcome, ToolError> {
    let caller = match support {
        FeatureSupport::NoRuntime => {
            return Err(ToolError::Failed(crate::mcp_dispatch_args::NO_MCP_RUNTIME.to_owned()));
        }
        FeatureSupport::Unsupported => {
            return Err(ToolError::Failed(
                "MCP resources and prompts are unavailable.".to_owned(),
            ));
        }
        FeatureSupport::Available(caller) => caller,
    };

    match input.with_request(|request| caller.call(request)) {
        Ok(result) => Ok(ToolOutcome::text(result.model_output).with_images(result.images)),
        Err(FeatureCallError::InputRequired) => Err(ToolError::Failed(INPUT_REQUIRED_FAILURE.to_owned())),
        Err(FeatureCallError::Failed { message }) => Err(ToolError::Failed(
            ExecutionFailure::from_error_name(ToolName::new(MCP_FEATURES).expect("a static tool name"), &message)
                .to_json(),
        )),
    }
}

/// The refusal a badly formed call comes back as.
fn refused(reason: &str) -> ToolError {
    ToolError::InvalidArguments(reason.to_owned())
}

/// The string under `name`, when there is one and it is a string.
fn string_field<'object>(object: &'object Map<String, Value>, name: &str) -> Option<&'object str> {
    object.get(name)?.as_str()
}

/// The action spelled `text`, by the name it goes by on the wire.
fn parse_action(text: &str) -> Option<FeatureAction> {
    [
        FeatureAction::ResourceList,
        FeatureAction::ResourceTemplates,
        FeatureAction::ResourceRead,
        FeatureAction::PromptList,
        FeatureAction::PromptGet,
        FeatureAction::PromptComplete,
        FeatureAction::ResourceComplete,
    ]
    .into_iter()
    .find(|action| action.label() == text)
}

/// Whether this action is about one named resource or prompt.
const fn needs_identity(action: FeatureAction) -> bool {
    !matches!(
        action,
        FeatureAction::ResourceList | FeatureAction::ResourceTemplates | FeatureAction::PromptList
    )
}

/// Whether this action completes one argument of something.
const fn completes(action: FeatureAction) -> bool {
    matches!(action, FeatureAction::PromptComplete | FeatureAction::ResourceComplete)
}

/// The prompt arguments to render with, or `None` if they are not usable.
fn arguments_json(object: &Map<String, Value>, action: FeatureAction) -> Option<String> {
    let Some(arguments) = object.get("arguments") else {
        return Some("{}".to_owned());
    };
    if action != FeatureAction::PromptGet {
        return None;
    }
    let arguments = arguments.as_object()?;
    if arguments.values().any(|value| !value.is_string()) {
        return None;
    }
    let rendered = serde_json::to_string(arguments).ok()?;
    (rendered.len() <= MAX_ARGUMENTS_JSON_BYTES).then_some(rendered)
}

/// The already-settled arguments, or `None` if they are not usable.
fn context_arguments(object: &Map<String, Value>, action: FeatureAction) -> Option<Vec<OwnedFeatureArgument>> {
    let Some(context) = object.get("context") else {
        return Some(Vec::new());
    };
    if !completes(action) {
        return None;
    }
    let context = context.as_object()?;
    if context.len() > MAX_CONTEXT_ARGUMENTS {
        return None;
    }

    let mut settled = Vec::with_capacity(context.len());
    let mut total_bytes: usize = 0;
    for (name, value) in context {
        let value = value.as_str()?;
        total_bytes = total_bytes.checked_add(name.len())?;
        total_bytes = total_bytes.checked_add(value.len())?;
        if total_bytes > MAX_CONTEXT_BYTES {
            return None;
        }
        settled.push(OwnedFeatureArgument {
            name: name.clone(),
            value: value.to_owned(),
        });
    }
    Some(settled)
}

#[cfg(test)]
mod tests;
