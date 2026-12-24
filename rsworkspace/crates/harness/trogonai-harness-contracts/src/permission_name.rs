//! The permission category a tool's calls are filed under.

use serde::{Deserialize, Serialize};

use trogonai_harness_types::ToolName;
use trogonai_harness_types::command_tool::is_shell_tool;

/// The permission category a tool's calls are filed under.
///
/// Several tools share one category, so a user who allows `edit` has allowed both
/// `write_file` and `edit_file` without having to know that runtime splits them. The
/// mapping is one way on purpose: a rule may also name a tool directly, and the rule
/// set tries both.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PermissionName(String);

impl PermissionName {
    /// The category `tool` belongs to.
    ///
    /// A category the tool declares comes first, so a tool that plays the edit role under a
    /// name of its own answers to the `edit` rules a person already wrote. Otherwise the name
    /// decides, and a name with no broader category is its own.
    #[must_use]
    pub fn for_tool(tool: &impl PermissionSubject) -> Self {
        match tool.declared_permission() {
            Some(declared) => declared.clone(),
            None => Self::for_name(tool.subject_name()),
        }
    }

    /// The category a tool known only by its name belongs to.
    fn for_name(tool: &ToolName) -> Self {
        if is_shell_tool(tool.as_str()) {
            return Self("terminal".to_owned());
        }
        let name = match tool.as_str() {
            "read_file" => "read",
            "write_file" | "edit_file" => "edit",
            "glob_files" => "glob",
            "grep_files" => "grep",
            "run_command" => "bash",
            "skill" | "install_skill" => "skill",
            other => other,
        };
        Self(name.to_string())
    }

    /// Names a category directly.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The category name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A tool as the permission rules see it.
///
/// A rule may name the tool or the category it is filed under, so whatever judges a call needs
/// both. A bare [`ToolName`] is filed by its name alone; a tool spec first offers the category
/// it declares.
pub trait PermissionSubject {
    /// The name a rule may name the tool by directly.
    fn subject_name(&self) -> &ToolName;

    /// The category the tool declares, when its name is not what decides it.
    fn declared_permission(&self) -> Option<&PermissionName> {
        None
    }
}

impl PermissionSubject for ToolName {
    fn subject_name(&self) -> &ToolName {
        self
    }
}

#[cfg(test)]
mod tests;
