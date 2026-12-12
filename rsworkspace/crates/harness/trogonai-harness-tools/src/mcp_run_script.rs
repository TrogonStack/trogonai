//! `mcp_run_script`: run a short program that calls MCP tools, and keep only
//! what it returns.
//!
//! Every MCP call the model makes directly is a model round trip, and every
//! result passes through its context. A program can chain several calls,
//! filter what comes back, and return only the answer, so intermediate data
//! never reaches the model. This is the "code mode" pattern.
//!
//! This file is the tool surface: its name, what the model is told, and the
//! argument check. Running a program needs the turn's dispatcher, because each
//! call the program makes is admitted and dispatched exactly as a direct call
//! would be, and a [`ToolContext`] carries no dispatcher. The agent's tool
//! runtime therefore runs the program in place of [`Tool::call`]; the call here
//! only answers a surface that bypassed that runtime.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use async_trait::async_trait;
use trogonai_harness_contracts::{PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_host::Host;

mod constants;
use constants::{CODE_DESCRIPTION, CODE_WITH_LSP, DESCRIPTION, ONLY_MCP, UNAVAILABLE, WITH_LSP};
pub use constants::{MAX_PROGRAM_BYTES, MCP_RUN_SCRIPT};

/// Runs a model-written program against the session's MCP tools.
#[derive(Debug)]
pub struct McpRunScriptTool {
    spec: ToolSpec,
}

impl Default for McpRunScriptTool {
    fn default() -> Self {
        Self::new()
    }
}

impl McpRunScriptTool {
    /// The tool as it ships.
    ///
    /// # Panics
    ///
    /// Never in practice: the shipped name is a valid tool name.
    #[must_use]
    pub fn new() -> Self {
        Self::described(DESCRIPTION.to_owned(), CODE_DESCRIPTION.to_owned())
    }

    /// The tool for a session with language servers, whose description also
    /// teaches the `lsp` object a program can call.
    #[must_use]
    pub fn with_language_services() -> Self {
        Self::described(
            DESCRIPTION.replace(ONLY_MCP, WITH_LSP),
            format!("{CODE_DESCRIPTION}{CODE_WITH_LSP}"),
        )
    }

    fn described(description: String, code_description: String) -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name(MCP_RUN_SCRIPT),
                description,
                input_schema: ObjectSchema::open(vec![("code", Property::string(code_description))], vec!["code"])
                    .to_value(),
                // The same risk as a selected dynamic MCP tool: a program can do
                // no more than the calls it makes, and each of those is gated
                // again on its own.
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
        }
    }
}

/// The program in `arguments`, or what is wrong with it.
///
/// # Errors
///
/// Returns a message the model can act on when `code` is missing, not a
/// string, blank, or larger than [`MAX_PROGRAM_BYTES`].
pub fn program(arguments: &serde_json::Value) -> Result<&str, String> {
    let Some(code) = arguments.get("code") else {
        return Err("mcp_run_script needs a `code` argument.".to_owned());
    };
    let Some(code) = code.as_str() else {
        return Err("`code` must be a string of JavaScript.".to_owned());
    };
    if code.trim().is_empty() {
        return Err("`code` is empty.".to_owned());
    }
    if code.len() > MAX_PROGRAM_BYTES {
        return Err(format!(
            "`code` is {} bytes; the limit is {MAX_PROGRAM_BYTES}.",
            code.len()
        ));
    }
    Ok(code)
}

#[async_trait(?Send)]
impl Tool for McpRunScriptTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        program(arguments).map(|_| ())
    }

    fn is_available(&self, host: &Host) -> bool {
        host.script_sandbox().is_some()
    }

    fn unavailable_reason(&self, _host: &Host) -> String {
        UNAVAILABLE.to_owned()
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Unsupported(
            "mcp_run_script runs only inside the agent's tool runtime.".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests;
