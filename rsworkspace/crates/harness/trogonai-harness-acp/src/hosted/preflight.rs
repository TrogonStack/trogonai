//! Redacted diagnostics for a rejected hosted initialization. Never echo request data.

use serde_json::Value;
use trogonai_harness_tooling::OutputLimit;
use trogonai_harness_tooling::host_tool_runtime::{HostToolRuntime, ParseError};

use super::{MAX_HOSTED_RESULT_BYTES, history};

pub(super) fn capabilities(params: &Value) -> &Value {
    let field = if params["protocolVersion"].as_u64().is_some_and(|version| version >= 2) {
        "capabilities"
    } else {
        "clientCapabilities"
    };
    &params[field]["_meta"]["libtrogonai"]
}

pub(crate) fn check(params: &Value) -> Result<(), &'static str> {
    let capabilities = capabilities(params);
    let instructions = capabilities["instructions"]
        .as_str()
        .ok_or("provide hosted instructions as text")?;
    if instructions.len() > 64 * 1024 {
        return Err("shorten instructions to at most 65536 UTF-8 bytes");
    }
    if instructions.contains('\0') {
        return Err("remove null characters from instructions");
    }
    HostToolRuntime::parse_hosted_manifest(&capabilities["tools"]).map_err(|reason| match reason {
        ParseError::HostToolDescriptionTooLarge => "shorten each tool description to at most 65536 UTF-8 bytes",
        ParseError::HostToolSchemaTooLarge => "reduce each serialized tool inputSchema to at most 65536 UTF-8 bytes",
        ParseError::InvalidHostToolName => "use tool names with 1 to 64 ASCII letters, digits, underscores or hyphens",
        ParseError::DuplicateHostToolName => "provide a unique name for each tool",
        ParseError::InvalidHostTool => {
            "provide a tools array with a name, description and inputSchema object for each tool"
        }
        ParseError::UnsupportedHostToolBehavior => "remove unsupported tool behavior",
    })?;
    let settings = &capabilities["hosted"];
    if let Some(limit) = settings.get("maxToolResultBytes")
        && !limit.as_u64().is_some_and(|bytes| {
            (OutputLimit::MIN_CONFIGURED_BYTES as u64..=MAX_HOSTED_RESULT_BYTES as u64).contains(&bytes)
        })
    {
        return Err("set maxToolResultBytes to an integer from 1024 to 524288");
    }
    if let Some(entries) = settings.get("history") {
        if entries.as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["role"] == "tool"
                    && item["text"]
                        .as_str()
                        .is_some_and(|text| text.len() > MAX_HOSTED_RESULT_BYTES)
            })
        }) {
            return Err("shorten each history tool result to at most 524288 UTF-8 bytes");
        }
        let history = serde_json::from_value(entries.clone())
            .map_err(|_| "provide history as user, assistant and tool messages with valid fields and object inputs")?;
        history::decode(history, None).map_err(
            |_| "check history tool inputs and images, then pair each call with its result in order by ID and name",
        )?;
    }
    Ok(())
}
