//! `run_script`: run a short program that calls tools, and keep only what it
//! returns.
//!
//! Every call the model makes directly is a model round trip, and every result
//! passes through its context. A program can chain several calls, filter what
//! comes back, and return only the answer, so intermediate data never reaches
//! the model. This is the "code mode" pattern.
//!
//! This file is the tool surface: its name, what the model is told, and the
//! argument check. Running a program needs the turn's dispatcher, because each
//! call the program makes is admitted and dispatched exactly as a direct call
//! would be, and a [`ToolContext`] carries no dispatcher. The agent's tool
//! runtime therefore runs the program in place of [`Tool::call`]; the call here
//! only answers a surface that bypassed that runtime.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use async_trait::async_trait;
use trogonai_harness_contracts::schema::DESCRIPTION_MAX_BYTES;
use trogonai_harness_contracts::{PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_host::Host;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::ToolName;

mod constants;
pub use constants::MAX_PROGRAM_BYTES;
use constants::{
    CODE_COMMANDS, CODE_LEAD, CODE_LSP, CODE_LSP_SHORT, CODE_MCP, CODE_MCP_SHORT, CODE_TAIL, CODE_TOOLS,
    CODE_TOOLS_UNNAMED, LEAD, LISTED, LSP, ONLY_MCP, REACHES_BUILT_INS, REACHES_CHANGES, REACHES_CHANGES_TOO,
    REACHES_COMMANDS, REACHES_LSP, REACHES_MCP, REACHES_MCP_SHORT, REACHES_TOOLS, TAIL, UNAVAILABLE,
};
pub use trogonai_harness_types::script_tool::SCRIPT_TOOL_NAME;

/// Whether a program may call `tool`: it opted in, the model is offered it, and
/// the account under a program's result can say what its calls did.
///
/// That account is all anybody is told of a program's calls, so the last part is
/// checked beside the opt-in: a tool passes when it changes nothing, when it
/// declares the one file change it makes, or when it runs commands to their end.
#[must_use]
pub fn script_callable(tool: &dyn Tool) -> bool {
    tool.script_callable()
        && tool.is_advertised()
        && (tool.spec().risk == ToolRisk::ReadOnly
            || tool.declared_file_change().is_some()
            || tool.script_commands().is_some())
}

/// What a program can reach in the session the tool is offered in.
///
/// The description is written from it, so a model is never told of an object
/// that would only refuse it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptReach {
    mcp: bool,
    language_services: bool,
    language_by_position: bool,
    /// The names a program calls as `tools.<name>`, in advertised order.
    tools: Vec<ToolName>,
    /// Whether one of `tools` changes files.
    changes_files: bool,
    /// Which of `tools` runs commands, when one does.
    commands: Option<ToolName>,
}

impl ScriptReach {
    /// What a program can call among the tools of `registry` that `offers`
    /// admits, and whether the session has an MCP server to call.
    ///
    /// `offers` answers for the session, so it has to leave out a tool the
    /// session's host cannot run.
    #[must_use]
    pub fn of(registry: &Registry, offers: impl Fn(&ToolSpec) -> bool, mcp: bool) -> Self {
        let mut reach = Self { mcp, ..Self::default() };
        for tool in registry.tools() {
            let spec = tool.spec();
            if !script_callable(tool.as_ref()) || !offers(spec) {
                continue;
            }
            if spec.name.as_str() == LSP {
                reach.language_services = true;
                reach.language_by_position = spec.input_schema.pointer("/properties/column").is_some();
            } else {
                reach.changes_files |= tool.declared_file_change().is_some();
                if tool.script_commands().is_some() {
                    reach.commands.get_or_insert_with(|| spec.name.clone());
                }
                reach.tools.push(spec.name.clone());
            }
        }
        reach
    }

    /// Whether there is nothing a program could call.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.mcp && !self.language_services && self.tools.is_empty()
    }

    /// What the model is told the tool is for.
    fn description(&self) -> String {
        let built_ins = self.language_services || !self.tools.is_empty();
        let commands = self.commands.is_some();
        [
            (true, LEAD),
            (self.mcp, if commands { REACHES_MCP_SHORT } else { REACHES_MCP }),
            (
                !commands && !self.tools.is_empty() && !self.changes_files,
                REACHES_TOOLS,
            ),
            (!commands && self.changes_files, REACHES_CHANGES),
            (commands, REACHES_BUILT_INS),
            (commands && self.changes_files, REACHES_CHANGES_TOO),
            (commands, REACHES_COMMANDS),
            (self.language_services, REACHES_LSP),
            (true, if built_ins { LISTED } else { ONLY_MCP }),
            (true, TAIL),
        ]
        .into_iter()
        .filter_map(|(said, text)| said.then_some(text))
        .collect()
    }

    /// The calls a program can make, said where the program is written.
    fn code_description(&self) -> String {
        let mut text = String::from(CODE_LEAD);
        if self.mcp {
            text.push_str(if self.commands.is_some() {
                CODE_MCP_SHORT
            } else {
                CODE_MCP
            });
        }
        if self.language_services {
            text.push_str(if self.language_by_position {
                constants::CODE_LSP_POSITION
            } else if self.commands.is_some() {
                CODE_LSP_SHORT
            } else {
                CODE_LSP
            });
        }
        let commands = self
            .commands
            .as_ref()
            .map(|name| format!(" `await tools.{name}({{ command }})`{CODE_COMMANDS}"))
            .unwrap_or_default();
        if !self.tools.is_empty() {
            text.push_str(CODE_TOOLS);
            let names: Vec<&str> = self.tools.iter().map(ToolName::as_str).collect();
            let named = format!(": {}.", names.join(", "));
            // A list cut short reads as the whole one, so a session with too
            // many names to fit is told how to ask for them instead.
            let fits = text.len() + named.len() + commands.len() + CODE_TAIL.len() <= DESCRIPTION_MAX_BYTES;
            text.push_str(if fits { &named } else { CODE_TOOLS_UNNAMED });
        }
        text.push_str(&commands);
        text.push_str(CODE_TAIL);
        text
    }
}

/// Runs a model-written program against the tools the session lets it call.
#[derive(Debug)]
pub struct RunScriptTool {
    spec: ToolSpec,
}

impl RunScriptTool {
    /// The tool for a session whose programs can call what `reach` holds, or
    /// `None` when that is nothing.
    #[must_use]
    pub fn reaching(reach: &ScriptReach) -> Option<Self> {
        (!reach.is_empty()).then(|| Self::described(reach.description(), reach.code_description()))
    }

    /// The tool for a session whose programs can call MCP tools and nothing else.
    ///
    /// # Panics
    ///
    /// Never in practice: the shipped name is a valid tool name.
    #[must_use]
    pub fn for_mcp() -> Self {
        let reach = ScriptReach {
            mcp: true,
            ..ScriptReach::default()
        };
        Self::described(reach.description(), reach.code_description())
    }

    fn described(description: String, code_description: String) -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name(SCRIPT_TOOL_NAME),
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
        return Err("run_script needs a `code` argument.".to_owned());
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
impl Tool for RunScriptTool {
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
            "run_script runs only inside the agent's tool runtime.".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests;
