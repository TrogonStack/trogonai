//! The body of the turn the agent itself asks for.
//!
//! [`request_body`] writes whatever a request says. This is the layer above it
//! that decides what an agent's request should say in the first place: which
//! tools a turn advertises once vision is in the picture, and whether the
//! model's profile wants it told who is asking.
//!
//! [`request_body`]: crate::request_body::request_body

use serde_json::Value;
use trogonai_harness_contracts::provider::{ProviderRequest, ToolChoice, ToolSelection, VisionMode};
use trogonai_harness_contracts::tool::ToolSpec;
use trogonai_harness_types::ModelProfile;

use crate::provider::USER_AGENT;
use crate::request_body::{
    MalformedRequestError, NotAnObjectBodyError, advertised_request_body, dynamic_function_declaration,
    tool_declaration, tool_name_selected,
};

/// Why an agent turn could not be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentRequestError {
    /// Some part of the conversation cannot be written as JSON.
    #[error(transparent)]
    Malformed(#[from] MalformedRequestError),
    /// Images were resolved for a turn that asks for no particular answer.
    ///
    /// The two travel together: resolving image bytes is what the vision worker
    /// does, and the vision worker is the caller that requires a schema back.
    #[error("a turn carrying resolved images must say what shape the answer takes")]
    MissingResponseFormat,
    /// A schema was required of a turn that resolved no images.
    #[error("a turn that requires a shaped answer must carry the images it is about")]
    ResponseFormatWithoutImages,
    /// The turn needs the vision tool and was not given it.
    #[error("this turn advertises the vision tool and none was offered")]
    VisionToolMissing,
    /// The written body could not be told who is asking.
    #[error(transparent)]
    Unidentifiable(#[from] NotAnObjectBodyError),
}

/// The body of one agent turn, tools and identity settled.
///
/// `vision` is the spec of the vision tool, which is consulted only when the
/// turn's [`VisionMode`] says images are in play. A turn that resolved its own
/// images is the vision worker's own turn and advertises what it was given.
///
/// # Errors
///
/// Returns [`AgentRequestError`] when the turn contradicts itself, when the
/// vision tool is needed and absent, or when the conversation cannot be written.
pub fn agent_request_body(request: &ProviderRequest, vision: Option<&ToolSpec>) -> Result<String, AgentRequestError> {
    let body = if request.images.is_empty() {
        if request.options.response_format.is_some() {
            return Err(AgentRequestError::ResponseFormatWithoutImages);
        }
        vision_advertised_body(request, vision)?
    } else {
        if request.options.response_format.is_none() {
            return Err(AgentRequestError::MissingResponseFormat);
        }
        advertised_request_body(request, &request.tools, &request.selected_dynamic, &request.tool_choice)?
    };
    Ok(identified(request, body)?)
}

/// The body of a turn that has no images of its own to answer about.
fn vision_advertised_body(request: &ProviderRequest, vision: Option<&ToolSpec>) -> Result<String, AgentRequestError> {
    match request.options.vision {
        VisionMode::Unavailable => Ok(advertised_request_body(
            request,
            &request.tools,
            &request.selected_dynamic,
            &request.tool_choice,
        )?),
        VisionMode::Required => {
            let vision = vision.ok_or(AgentRequestError::VisionToolMissing)?;
            let only = [vision.clone()];
            Ok(advertised_request_body(request, &only, &[], &ToolChoice::Required)?)
        }
        VisionMode::Optional => {
            let vision = vision.ok_or(AgentRequestError::VisionToolMissing)?;
            let mut tools = request.tools.clone();
            tools.push(vision.clone());
            Ok(advertised_request_body(
                request,
                &tools,
                &request.selected_dynamic,
                &request.tool_choice,
            )?)
        }
    }
}

/// The `tools` array one agent turn advertises.
///
/// # Errors
///
/// Returns [`AgentRequestError::VisionToolMissing`] when vision mode requires
/// the vision tool and none was offered.
pub fn agent_tools_json(
    selection: &ToolSelection,
    vision_mode: VisionMode,
    vision: Option<&ToolSpec>,
) -> Result<Vec<Value>, AgentRequestError> {
    if vision_mode == VisionMode::Required {
        let vision = vision.ok_or(AgentRequestError::VisionToolMissing)?;
        return Ok(vec![tool_declaration(vision)]);
    }

    let mut out = Vec::new();
    for tool in &selection.advertised {
        out.push(tool_declaration(tool));
    }
    for tool in &selection.additional {
        if tool_name_selected(&selection.advertised, tool.name.as_str()) {
            continue;
        }
        out.push(tool_declaration(tool));
    }
    for tool in &selection.selected_dynamic {
        if tool_name_selected(&selection.advertised, tool.name.as_str()) {
            continue;
        }
        out.push(dynamic_function_declaration(tool));
    }
    if vision_mode == VisionMode::Optional && !tool_name_selected(&selection.advertised, "vision") {
        let vision = vision.ok_or(AgentRequestError::VisionToolMissing)?;
        out.push(tool_declaration(vision));
    }
    Ok(out)
}

/// The same body, saying which program is asking, for a model whose profile
/// reads it.
fn identified(request: &ProviderRequest, body: String) -> Result<String, NotAnObjectBodyError> {
    if !ModelProfile::for_model(&request.model).sends_request_user_agent {
        return Ok(body);
    }
    crate::request_body::with_request_user_agent(&body, USER_AGENT)
}

#[cfg(test)]
mod tests;
