//! Stored rules, and the order in which they settle a call.
//!
//! Rules are ordered and the last match wins, so a broad rule followed by a
//! narrow one narrows it and the reverse widens it. Nothing here consults the
//! filesystem or the user: a rule set answers only what the user already wrote
//! down, and `None` means it has no opinion.

use serde::{Deserialize, Serialize};

use trogonai_harness_contracts::{DenyingRule, PermissionAction, PermissionMode, RuleDecision};
use trogonai_harness_types::ToolName;
use trogonai_harness_types::command_tool::{SHELL_TOOL_NAME, is_shell_tool};
use trogonai_harness_types::script_tool::{LEGACY_SCRIPT_TOOL_NAME, is_script_tool};

use crate::domain::DomainPattern;
use crate::pattern::GlobPattern;

mod constants;
pub use constants::{WEB_FETCH_PERMISSION, WEB_SEARCH_PERMISSION};
pub use trogonai_harness_contracts::{PermissionName, PermissionSubject};

/// One stored rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRule {
    /// Which permission category or tool name this applies to. A pattern, so
    /// `*` is how a user writes a rule covering everything.
    pub permission: GlobPattern,
    /// Which targets within that category it applies to.
    pub pattern: GlobPattern,
    /// What to do about them.
    pub action: PermissionAction,
    /// What to do instead, shown to the model when this rule refuses a call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

impl PermissionRule {
    /// Builds a rule.
    #[must_use]
    pub fn new(permission: impl Into<GlobPattern>, pattern: impl Into<GlobPattern>, action: PermissionAction) -> Self {
        Self {
            permission: permission.into(),
            pattern: pattern.into(),
            action,
            fix: None,
        }
    }

    /// The same rule, telling the model what to do instead when it refuses a call.
    #[must_use]
    pub fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    /// What this rule decides about a call it matches.
    #[must_use]
    pub fn decision(&self) -> RuleDecision {
        RuleDecision::from(self.action)
    }

    /// This rule as the model is shown it when it refuses a call.
    #[must_use]
    pub fn denying(&self) -> DenyingRule {
        DenyingRule::new(self.permission.as_str(), self.pattern.as_str(), self.fix.as_deref())
    }

    fn covers(&self, permission: &PermissionName, tool: Option<&ToolName>) -> bool {
        covers(&self.permission, permission, tool)
    }
}

/// Whether a pattern written where a permission category goes selects this call.
///
/// Shared with session grants, which key on the same two-way match: a rule or a
/// grant may name the category (`edit`) or the tool (`write_file`), and the two
/// must be interchangeable or the same approval means different things depending
/// on which word the user happened to use.
///
/// A pattern naming `shell` also selects every other shell tool: `shell_session` is `shell`
/// with the interactive fields, and a rule or grant someone wrote for `shell` would otherwise
/// stop at the tool boundary the runtime drew for schema size. A pattern naming `shell_session`
/// selects only that tool.
///
/// A pattern naming `mcp_run_script` still selects `run_script`, its name since: a `deny` written
/// before the rename would otherwise stop refusing scripts without anyone touching it.
pub(crate) fn covers(pattern: &GlobPattern, permission: &PermissionName, tool: Option<&ToolName>) -> bool {
    pattern.matches(permission.as_str())
        || tool.is_some_and(|tool| {
            pattern.matches(tool.as_str())
                || (is_shell_tool(tool.as_str()) && pattern.matches(SHELL_TOOL_NAME))
                || (is_script_tool(tool.as_str()) && pattern.matches(LEGACY_SCRIPT_TOOL_NAME))
        })
}

/// Why a run's own rules cannot be enforced as given.
///
/// Each variant displays as the identifier headless output documents for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RunRulesRefusedError {
    /// A rule would have widened the refusal that stands in for settings
    /// rules nobody could read.
    #[error("{}", self.identifier())]
    SettingsUnreadable,
    /// A `deny` rule was given to a run in full access, where no rule applies,
    /// so the refusal it asks for would silently not happen.
    #[error("{}", self.identifier())]
    DenyIgnoredInFullAccess,
}

/// The former name of [`RunRulesRefusedError`].
pub type RunRulesRefused = RunRulesRefusedError;

impl RunRulesRefusedError {
    /// The refusal `message` reports, when it carries one's identifier.
    ///
    /// A component boundary carries a refused session open as text only, so
    /// this is how its host tells a refused rule from any other failure.
    #[must_use]
    pub fn named_in(message: &str) -> Option<Self> {
        [Self::SettingsUnreadable, Self::DenyIgnoredInFullAccess]
            .into_iter()
            .find(|refusal| message.contains(refusal.identifier()))
    }

    /// The identifier headless output documents for this refusal.
    const fn identifier(self) -> &'static str {
        match self {
            Self::SettingsUnreadable => "PermissionRulesUnreadable",
            Self::DenyIgnoredInFullAccess => "DenyRuleIgnoredInFullAccess",
        }
    }
}

/// The user's stored rules, in the order they were written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PermissionRuleSet {
    rules: Vec<PermissionRule>,
}

impl PermissionRuleSet {
    /// Collects rules, preserving order.
    #[must_use]
    pub fn new(rules: Vec<PermissionRule>) -> Self {
        Self { rules }
    }

    /// The rules, in order.
    #[must_use]
    pub fn rules(&self) -> &[PermissionRule] {
        &self.rules
    }

    /// These rules with a run's own rules after them, so a run's rule wins
    /// where both match and every earlier rule still applies where only it
    /// does.
    ///
    /// `unreadable` says these rules are the refusal standing in for settings
    /// nobody could read. `mode` is the mode the run will enforce them under.
    ///
    /// # Errors
    /// Returns [`RunRulesRefusedError`] when the run's rules could not be enforced
    /// as given: anything but a `deny` after unreadable settings would turn a
    /// policy nobody could read into permission nobody gave, and full access
    /// applies no rule at all, so a `deny` given to it would silently not
    /// happen.
    pub fn followed_by_run(
        &self,
        run: &[PermissionRule],
        unreadable: bool,
        mode: PermissionMode,
    ) -> Result<Self, RunRulesRefusedError> {
        let is_deny = |rule: &PermissionRule| rule.action == PermissionAction::Deny;
        if mode == PermissionMode::Yolo && run.iter().any(is_deny) {
            return Err(RunRulesRefusedError::DenyIgnoredInFullAccess);
        }
        if unreadable && !run.iter().all(is_deny) {
            return Err(RunRulesRefusedError::SettingsUnreadable);
        }
        let mut rules = self.rules.clone();
        rules.extend_from_slice(run);
        Ok(Self::new(rules))
    }

    /// What the rules say about `target` under `permission`.
    ///
    /// `fallback` is returned when no rule matches, so a caller with its own
    /// default does not have to unpack [`RuleDecision::None`].
    #[must_use]
    pub fn decision_for(&self, permission: &PermissionName, target: &str, fallback: RuleDecision) -> RuleDecision {
        self.matched(permission, None, target).unwrap_or(fallback)
    }

    /// What the rules say about `target` for a specific tool.
    ///
    /// Wider than [`Self::decision_for`]: a rule naming the tool directly matches
    /// too, which is how a user narrows `edit` down to just `write_file`. The
    /// category is the one the tool declares, and otherwise the one its name implies.
    #[must_use]
    pub fn decision_for_tool(
        &self,
        tool: &impl PermissionSubject,
        target: &str,
        fallback: RuleDecision,
    ) -> RuleDecision {
        self.rule_for_tool(tool, target)
            .map_or(fallback, PermissionRule::decision)
    }

    /// The rule that decides `tool` on `target`, so a caller that refuses can name it.
    #[must_use]
    pub fn rule_for_tool(&self, tool: &impl PermissionSubject, target: &str) -> Option<&PermissionRule> {
        self.matched_rule(&PermissionName::for_tool(tool), Some(tool.subject_name()), target)
    }

    /// Whether the rules prove they refuse every possible target of `tool`.
    ///
    /// This is what lets a denied tool be dropped from the advertised list rather
    /// than advertised and refused: hiding a tool the model could still use for
    /// some target would silently shrink what the runtime can do.
    /// A false result can also mean that a wildcard exception's closure could
    /// not be proven; individual calls still use the complete rule matcher.
    ///
    /// `web_fetch` never qualifies, whether it is the tool's name or the category it
    /// declares, because its targets are domains and a blanket pattern is not a domain,
    /// so no rule can cover all of them.
    #[must_use]
    pub fn denies_all_targets_for_tool(&self, tool: &impl PermissionSubject) -> bool {
        let permission = PermissionName::for_tool(tool);
        if tool.subject_name().as_str() == WEB_FETCH_PERMISSION || permission.as_str() == WEB_FETCH_PERMISSION {
            return false;
        }
        self.denies_all_targets(&permission, Some(tool.subject_name()))
    }

    /// Whether the rules prove they refuse every target of a permission category.
    ///
    /// As with [`Self::denies_all_targets_for_tool`], uncertainty returns false.
    #[must_use]
    pub fn denies_all_targets_for_permission(&self, permission: &PermissionName) -> bool {
        self.denies_all_targets(permission, None)
    }

    fn matched(&self, permission: &PermissionName, tool: Option<&ToolName>, target: &str) -> Option<RuleDecision> {
        self.matched_rule(permission, tool, target)
            .map(PermissionRule::decision)
    }

    fn matched_rule(
        &self,
        permission: &PermissionName,
        tool: Option<&ToolName>,
        target: &str,
    ) -> Option<&PermissionRule> {
        if permission.as_str() == WEB_FETCH_PERMISSION {
            return self.matched_web_fetch(target);
        }
        self.rules.iter().rfind(|rule| {
            rule.covers(permission, tool)
                && rule_target_matches(permission, RuleDecision::from(rule.action), &rule.pattern, target)
        })
    }

    /// How many `web_fetch` rules can never match anything.
    ///
    /// A `web_fetch` rule is compared by exact equality against a canonical `domain:` pattern,
    /// so one written as a glob is not a broad rule: it is a rule that matches nothing. A
    /// person who wrote `web_fetch: *.example.com` to allow a site, or to deny one, has
    /// neither, and the only way they find out is a surface counting these and saying so.
    #[must_use]
    pub fn web_fetch_rules_that_can_never_match(&self) -> usize {
        self.rules
            .iter()
            .filter(|rule| {
                rule.permission.as_str() == WEB_FETCH_PERMISSION && !DomainPattern::is_canonical(rule.pattern.as_str())
            })
            .count()
    }

    fn matched_web_fetch(&self, target: &str) -> Option<&PermissionRule> {
        if !DomainPattern::is_canonical(target) {
            return None;
        }
        self.rules.iter().rfind(|rule| {
            rule.permission.as_str() == WEB_FETCH_PERMISSION
                && DomainPattern::is_canonical(rule.pattern.as_str())
                && rule.pattern.as_str() == target
        })
    }

    /// A blanket deny stands only if nothing after it lets anything back through.
    ///
    /// A pattern is not a representative target: later denies may match its
    /// spelling without covering its whole language. Only proven coverage can
    /// close a wildcard exception; uncertainty must keep the tool available.
    fn denies_all_targets(&self, permission: &PermissionName, tool: Option<&ToolName>) -> bool {
        let mut last_global_deny = None;
        for (index, rule) in self.rules.iter().enumerate() {
            if !rule.covers(permission, tool) || !rule.pattern.is_global() {
                continue;
            }
            last_global_deny = match rule.action {
                PermissionAction::Deny => Some(index),
                PermissionAction::Allow | PermissionAction::Ask => None,
            };
        }

        let Some(deny_index) = last_global_deny else {
            return false;
        };
        for (index, rule) in self.rules.iter().enumerate().skip(deny_index + 1) {
            if !rule.covers(permission, tool) || rule.action == PermissionAction::Deny {
                continue;
            }
            if !contains_wildcard(rule.pattern.as_str()) {
                if matches!(
                    self.matched(permission, tool, rule.pattern.as_str()),
                    Some(RuleDecision::Allow | RuleDecision::Ask)
                ) {
                    return false;
                }
                continue;
            }
            if permission.as_str() == "bash"
                && rule.action == PermissionAction::Allow
                && !is_static_command(rule.pattern.as_str(), true)
            {
                continue;
            }
            if !self.rules[index + 1..].iter().any(|later| {
                later.covers(permission, tool)
                    && later.action == PermissionAction::Deny
                    && deny_covers_pattern(&later.pattern, &rule.pattern)
            }) {
                return false;
            }
        }
        true
    }
}

fn deny_covers_pattern(deny: &GlobPattern, exception: &GlobPattern) -> bool {
    if deny == exception {
        return true;
    }
    let prefix = deny.as_str().trim_end_matches('*');
    if prefix.len() == deny.as_str().len() || contains_wildcard(prefix) {
        return false;
    }
    exception.as_str().starts_with(prefix)
        && exception.as_str().strip_suffix("/**").is_none_or(|root| {
            // Tree patterns also match their root without its separator.
            let root = if root.is_empty() { "/" } else { root };
            root.starts_with(prefix)
        })
}

/// Whether the reference's name rule calls this tool one that changes what is on disk.
///
/// Keyed on the advertised tool name rather than on a tool's risk classification, because the
/// question is narrower than "does this have effects": a tool that posts to the network is
/// irreversible and changes nothing a person can look at afterwards in their editor.
///
/// Kept so the parity fixtures can pin the reference's answer. No gate decision reads it:
/// dispatch asks the tool's [`file_mutation`](trogonai_harness_contracts::Tool::file_mutation)
/// declaration, so a host tool that declares a change under another name is judged as one.
#[must_use]
pub fn mutates_the_filesystem(tool: &str) -> bool {
    matches!(tool, "write_file" | "edit_file")
}

fn rule_target_matches(
    permission: &PermissionName,
    action: RuleDecision,
    pattern: &GlobPattern,
    candidate: &str,
) -> bool {
    if permission.as_str() != "bash" {
        return pattern.matches(candidate);
    }
    if action != RuleDecision::Allow {
        return refusal_matches(pattern, candidate);
    }

    if !contains_wildcard(pattern.as_str()) {
        return pattern.as_str() == candidate;
    }
    if !is_static_command(pattern.as_str(), true) || !is_static_command(candidate, false) {
        return false;
    }
    static_command_wildcard_match(pattern.as_str(), candidate)
}

/// Whether a deny or ask shell rule covers the command.
fn refusal_matches(pattern: &GlobPattern, candidate: &str) -> bool {
    if matches_with_blanks_collapsed(pattern, candidate) {
        return true;
    }
    pattern.matches(candidate)
}

/// Whether a refusing shell rule matches once every run of blanks is one space.
///
/// A shell reads `rm  -rf /` and `rm<TAB>-rf /` as the same words as `rm -rf /`,
/// and a wildcard allow such as `bash: *` admits all three spellings, so a deny
/// or ask rule compared byte for byte would refuse only the one a person typed
/// and let the others through. Collapsing blanks can only widen what a refusal
/// covers, never narrow it: the byte-for-byte comparison still runs first, and
/// a refusal that also catches a quoted run of blanks asks or denies more, not
/// less.
fn matches_with_blanks_collapsed(pattern: &GlobPattern, candidate: &str) -> bool {
    GlobPattern::new(blanks_collapsed(pattern.as_str())).matches(&blanks_collapsed(candidate))
}

/// The text with blanks at either end dropped and every inner run of them one space.
fn blanks_collapsed(text: &str) -> String {
    text.split([' ', '\t'])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn contains_wildcard(pattern: &str) -> bool {
    pattern.bytes().any(|byte| matches!(byte, b'*' | b'?'))
}

fn is_static_command(command: &str, allow_wildcards: bool) -> bool {
    if command.is_empty() || first_word_is_assignment(command) {
        return false;
    }

    let bytes = command.as_bytes();
    let mut index = 0;
    let mut in_word = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if matches!(byte, b' ' | b'\t') {
            if !in_word {
                return false;
            }
            while index < bytes.len() && matches!(bytes[index], b' ' | b'\t') {
                index += 1;
            }
            if index == bytes.len() {
                return false;
            }
            in_word = false;
            continue;
        }

        if byte == b'\'' {
            let literal_start = index + 1;
            let Some(relative_end) = bytes[literal_start..].iter().position(|candidate| *candidate == b'\'') else {
                return false;
            };
            let literal_end = literal_start + relative_end;
            if bytes[literal_start..literal_end]
                .iter()
                .any(|candidate| matches!(candidate, 0 | b'\r' | b'\n'))
            {
                return false;
            }
            in_word = true;
            index = literal_end + 1;
            continue;
        }

        if !(is_static_unquoted_byte(byte) || allow_wildcards && matches!(byte, b'*' | b'?')) {
            return false;
        }
        in_word = true;
        index += 1;
    }
    in_word
}

fn first_word_is_assignment(command: &str) -> bool {
    let first_word = command.split_once([' ', '\t']).map_or(command, |(first, _)| first);
    let Some((name, _)) = first_word.split_once('=') else {
        return false;
    };
    let Some(first) = name.bytes().next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && name
            .bytes()
            .skip(1)
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn is_static_unquoted_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'_' | b'.' | b'/' | b',' | b':' | b'+' | b'=' | b'%' | b'@' | b'-'
        )
}

fn static_command_wildcard_match(pattern: &str, candidate: &str) -> bool {
    let pattern = pattern.as_bytes();
    let candidate = candidate.as_bytes();
    let mut pattern_index = 0;
    let mut candidate_index = 0;
    let mut in_single_quote = false;
    let mut star_index = None;
    let mut star_candidate_index = 0;

    while candidate_index < candidate.len() {
        if pattern_index < pattern.len() {
            let byte = pattern[pattern_index];
            if !in_single_quote && byte == b'*' {
                star_index = Some(pattern_index);
                pattern_index += 1;
                star_candidate_index = candidate_index;
                continue;
            }
            if (!in_single_quote && byte == b'?') || byte == candidate[candidate_index] {
                if byte == b'\'' {
                    in_single_quote = !in_single_quote;
                }
                pattern_index += 1;
                candidate_index += 1;
                continue;
            }
        }

        let Some(star) = star_index else {
            return false;
        };
        star_candidate_index += 1;
        candidate_index = star_candidate_index;
        pattern_index = star + 1;
        in_single_quote = false;
    }

    while pattern_index < pattern.len() && !in_single_quote && pattern[pattern_index] == b'*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

#[cfg(test)]
mod tests;
