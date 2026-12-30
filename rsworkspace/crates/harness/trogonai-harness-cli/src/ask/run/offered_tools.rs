//! Which registered tools an `ask` run offers the model.
//!
//! Every tool the model is offered is re-sent with every model call, so a tool an
//! unattended run never uses still costs its definition on each one. These tools are
//! left out of `trogonai-agent ask` unless `--tools` asks for them:
//!
//! - `ask_user_question` and `open_file` need a person or a desktop, which an
//!   unattended run does not have.
//! - `subagent`, `memory`, `install_skill`, `semantic_search`, `web_search` and
//!   `web_fetch` are for work a coding task rarely needs, and `shell` covers what
//!   they would do in a pinch (`curl` for a URL, `grep` for a search).
//!
//! Measured on coding suites, offering the rest cut the prompt tokens a run sent by
//! about a quarter, with no change in how often the code passed its tests.
//!
//! The composition root decides this rather than the tools crate, because only it
//! knows the run is unattended: the interactive session offers everything.

mod constants;

use std::collections::BTreeSet;

pub(crate) use constants::ON_REQUEST;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::ToolName;
use trogonai_harness_types::command_tool::{CommandTool, SHELL_TOOL_NAME};
use trogonai_harness_types::script_tool::{SCRIPT_TOOL_NAME, is_script_tool};

/// What `--tools` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OfferedTools {
    /// A closed set. Missing tools make the run fail before the first request.
    Only(BTreeSet<ToolName>),
    /// Every registered tool, as an interactive session offers.
    Every,
    /// Every registered tool except [`ON_REQUEST`], adjusted by name.
    Unattended { add: Vec<ToolName>, remove: Vec<ToolName> },
}

/// Why a `--tools` value was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum OfferedToolsError {
    /// The selection did not match any supported form.
    #[error("--tools takes `all`, `only:name,...`, or a list of +name and -name entries; got `{0}`")]
    Unrecognized(String),
    /// A selection contained an invalid tool name.
    #[error("--tools names `{0}`, which is not a tool name")]
    InvalidName(String),
}

impl OfferedTools {
    /// What an `ask` run offers when `--tools` is not given.
    pub(crate) const fn unattended() -> Self {
        Self::Unattended {
            add: Vec::new(),
            remove: Vec::new(),
        }
    }

    /// Reads `all`, an exact `only:` list, or `+name` and `-name` adjustments.
    ///
    /// The adjustment form follows pi's `--tools +name,-name`, so a run can add back the
    /// one tool it needs without restating the rest.
    pub(crate) fn parse(value: &str) -> Result<Self, OfferedToolsError> {
        if value.trim() == "all" {
            return Ok(Self::Every);
        }
        if let Some(list) = value.strip_prefix("only:") {
            let mut names = BTreeSet::new();
            for entry in list.split(',').map(str::trim) {
                if entry.is_empty() || entry.starts_with(['+', '-']) {
                    return Err(OfferedToolsError::InvalidName(entry.to_owned()));
                }
                let name = ToolName::new(entry).map_err(|_| OfferedToolsError::InvalidName(entry.to_owned()))?;
                if !names.insert(name) {
                    return Err(OfferedToolsError::Unrecognized(value.to_owned()));
                }
            }
            return Ok(Self::Only(names));
        }
        let mut add = Vec::new();
        let mut remove = Vec::new();
        for entry in value.split(',').map(str::trim) {
            let (list, name) = if let Some(name) = entry.strip_prefix('+') {
                (&mut add, name)
            } else if let Some(name) = entry.strip_prefix('-') {
                (&mut remove, name)
            } else {
                return Err(OfferedToolsError::Unrecognized(entry.to_owned()));
            };
            // A run that turned scripts off by the tool's retired name still means it.
            let name = if is_script_tool(name) { SCRIPT_TOOL_NAME } else { name };
            let name = ToolName::new(name).map_err(|_| OfferedToolsError::InvalidName(name.to_owned()))?;
            list.push(name);
        }
        Ok(Self::Unattended { add, remove })
    }

    /// Takes the tools this run does not offer out of `registry`, answering what was left out.
    ///
    /// Only registered tools are reported, so the run is never told a tool exists that it
    /// was never going to have. An adjustment naming a tool that is not registered is
    /// returned separately, for the caller to warn about.
    pub(crate) fn apply(&self, registry: &mut Registry) -> Applied {
        if let Self::Only(names) = self {
            let left_out: Vec<_> = registry
                .names()
                .filter(|name| !names.contains(*name))
                .cloned()
                .collect();
            for name in &left_out {
                registry.remove(name);
            }
            // The caller checks the final advertisement, including mode and permission rules.
            return Applied {
                left_out,
                unknown: Vec::new(),
            };
        }
        let Self::Unattended { add, remove } = self else {
            return Applied::default();
        };
        let mut leave_out: BTreeSet<ToolName> = ON_REQUEST
            .iter()
            .filter_map(|name| ToolName::new(*name).ok())
            .filter(|name| !add.contains(name))
            .collect();
        leave_out.extend(remove.iter().cloned());
        // `shell_session` is `shell` with the interactive fields, so withholding `shell`
        // withholds it too, the way a permission rule naming `shell` covers it. A shell tool
        // named back with `+` stays.
        if remove.iter().any(|name| name.as_str() == SHELL_TOOL_NAME) {
            leave_out.extend(
                CommandTool::shell_names()
                    .filter_map(|name| ToolName::new(name).ok())
                    .filter(|name| !add.contains(name)),
            );
        }

        let mut applied = Applied::default();
        for name in add.iter().chain(remove) {
            if registry.get(name).is_none() {
                applied.unknown.push(name.clone());
            }
        }
        for name in leave_out {
            if registry.remove(&name).is_some() {
                applied.left_out.push(name);
            }
        }
        applied
    }
}

/// What [`OfferedTools::apply`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Applied {
    /// Registered tools taken out, in name order.
    pub(crate) left_out: Vec<ToolName>,
    /// Names `--tools` adjusted that this run has no tool for.
    pub(crate) unknown: Vec<ToolName>,
}

impl Applied {
    /// The line the model is told about the tools it was not given, if any were held back.
    ///
    /// Without it a model that expects a fetch tool tends to call one by a guessed name
    /// (`fetch_url`, `read_url`) and spend a round trip on the refusal before falling
    /// back. Naming what is absent, and what to use instead, removes the guess.
    pub(crate) fn notice(&self, shell_offered: bool) -> Option<String> {
        if self.left_out.is_empty() {
            return None;
        }
        let names = self
            .left_out
            .iter()
            .map(|name| format!("`{}`", name.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut notice = format!("This run does not offer {names}; do not call them.");
        if shell_offered {
            notice.push_str(" Use `shell` for work they would do");
            if self.left_out.iter().any(|name| name.as_str() == "web_fetch") {
                notice.push_str(", such as `curl` to fetch a URL");
            }
            notice.push('.');
        }
        Some(notice)
    }
}

#[cfg(test)]
mod tests;
