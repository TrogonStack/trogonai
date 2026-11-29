//! What the runtime will and will not do, rendered for whoever asked.
//!
//! The rules and grants are borrowed rather than owned. A snapshot is taken to
//! be rendered immediately, and copying the rule set to describe it would let
//! the description outlive the state it describes.

use std::path::Path;

use serde::Serialize;

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::permission::SessionGrantTargetMatching;
use trogonai_harness_types::{OutputFormat, path};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::grant::{SessionGrant, SessionGrants};
use crate::rule::PermissionRuleSet;

/// The permission state of a session, ready to be rendered.
#[derive(Debug, Clone, Copy)]
pub struct PermissionsSnapshot<'a> {
    root: &'a WorkspaceRoot,
    mode: PermissionMode,
    grants: &'a SessionGrants,
    rules: &'a PermissionRuleSet,
    runtime_grants_available: bool,
}

impl<'a> PermissionsSnapshot<'a> {
    /// Takes a snapshot of what these rules and grants currently say.
    #[must_use]
    pub const fn new(
        root: &'a WorkspaceRoot,
        mode: PermissionMode,
        grants: &'a SessionGrants,
        rules: &'a PermissionRuleSet,
    ) -> Self {
        Self {
            root,
            mode,
            grants,
            rules,
            runtime_grants_available: true,
        }
    }

    /// Records that this runtime cannot take new grants at all.
    #[must_use]
    pub const fn without_runtime_grants(mut self) -> Self {
        self.runtime_grants_available = false;
        self
    }

    /// Renders in the format that was asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The `[permissions]`-prefixed lines a command prints.
    ///
    /// Every line carries the prefix, including the ones inside a list, because
    /// this goes to a stream interleaved with everything else the runtime is saying and a
    /// bare ` - edit -> src` line has no way to say what it is a list of.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = format!("[permissions] mode={}\n", self.mode.display_label());

        if self.rules.rules().is_empty() {
            out.push_str("[permissions] configured rules: (none)\n");
        } else {
            out.push_str("[permissions] configured rules:\n");
            for rule in self.rules.rules() {
                out.push_str(&format!(
                    " - {} {} -> {}\n",
                    rule.action.label(),
                    rule.permission.as_str(),
                    rule.pattern.as_str()
                ));
            }
        }

        if self.grants.is_empty() {
            out.push_str("[permissions] session grants: (none)\n");
            return out;
        }

        out.push_str("[permissions] session grants:\n");
        for grant in self.grants.grants() {
            out.push_str(&format!(
                " - {} -> {}\n",
                grant.permission.as_str(),
                self.display_target(grant)
            ));
        }
        out
    }

    /// The same facts without the prefix, for a panel that already has a title.
    ///
    /// Ends without a trailing newline, unlike [`PermissionsSnapshot::render_text`].
    /// A panel body is placed rather than printed, so a newline at the end is a
    /// blank line the caller has to trim.
    #[must_use]
    pub fn render_interactive_body(&self) -> String {
        let mut out = format!("mode={}\n", self.mode.display_label());

        if self.rules.rules().is_empty() {
            out.push_str("configured rules: (none)\n");
        } else {
            out.push_str("configured rules:\n");
            for rule in self.rules.rules() {
                out.push_str(&format!(
                    " - {} {} -> {}\n",
                    rule.action.label(),
                    rule.permission.as_str(),
                    rule.pattern.as_str()
                ));
            }
        }

        if self.grants.is_empty() {
            out.push_str("session grants: (none)");
            return out;
        }

        out.push_str("session grants:\n");
        let grants = self.grants.grants();
        for (index, grant) in grants.iter().enumerate() {
            out.push_str(&format!(
                " - {} -> {}",
                grant.permission.as_str(),
                self.display_target(grant)
            ));
            if index + 1 < grants.len() {
                out.push('\n');
            }
        }
        out
    }

    /// The mode as a person reads it.
    #[must_use]
    pub const fn mode_label(&self) -> &'static str {
        self.mode.display_label()
    }

    /// One line per session grant, as the grant is displayed.
    #[must_use]
    pub fn session_grant_lines(&self) -> Vec<String> {
        self.grants
            .grants()
            .iter()
            .map(|grant| format!("{} -> {}", grant.permission.as_str(), self.display_target(grant)))
            .collect()
    }

    /// Renders one JSON document in stable key order.
    #[must_use]
    pub fn render_json(&self) -> String {
        let document = SnapshotJson {
            kind: "permissions",
            mode: self.mode.display_label(),
            grant_count: self.grants.grants().len(),
            grant_scope: "session",
            runtime_grants_available: self.runtime_grants_available,
            rules_scope: "persistent_config",
            rules: self
                .rules
                .rules()
                .iter()
                .map(|rule| RuleJson {
                    permission: rule.permission.as_str(),
                    pattern: rule.pattern.as_str(),
                    action: rule.action.label(),
                })
                .collect(),
            grants: self
                .grants
                .grants()
                .iter()
                .map(|grant| GrantJson {
                    tool_name: grant.permission.as_str(),
                    target_path: grant.pattern.as_str(),
                    target_matching: grant.target_matching,
                    display_target: self.display_target(grant),
                })
                .collect(),
        };
        serde_json::to_string(&document).expect("a snapshot of strings and counts serializes")
    }

    /// How a grant's target is shown once the workspace is known.
    ///
    /// A command grant is shown as it is stored, because the stored form is the
    /// command the user approved and there is no root to measure it against. A
    /// path grant is measured from the workspace root, which for a path outside
    /// the workspace means climbing out of it; Anything
    /// else, a domain or a bare tool name, is already what it should read as.
    fn display_target(&self, grant: &SessionGrant) -> String {
        let target = grant.pattern.as_str();
        if matches!(grant.permission.as_str(), "run_command" | "bash") {
            return target.to_owned();
        }
        let path = Path::new(target);
        if path.is_absolute() {
            return path::relative(self.root.as_path(), path).display().to_string();
        }
        target.to_owned()
    }
}

#[derive(Serialize)]
struct SnapshotJson<'a> {
    kind: &'a str,
    mode: &'a str,
    grant_count: usize,
    grant_scope: &'a str,
    runtime_grants_available: bool,
    rules_scope: &'a str,
    rules: Vec<RuleJson<'a>>,
    grants: Vec<GrantJson<'a>>,
}

#[derive(Serialize)]
struct RuleJson<'a> {
    permission: &'a str,
    pattern: &'a str,
    action: &'a str,
}

#[derive(Serialize)]
struct GrantJson<'a> {
    tool_name: &'a str,
    target_path: &'a str,
    #[serde(skip_serializing_if = "SessionGrantTargetMatching::is_pattern")]
    target_matching: SessionGrantTargetMatching,
    display_target: String,
}

#[cfg(test)]
mod tests;
