//! The text a stored rule's pattern is compared against.
//!
//! A rule is written the way a person writes one: `bash: npm test`,
//! `read: src/**`. What a call reduces to is not written that way at all. A
//! shell call reduces to the directory it would run in, two colons, and an
//! encoded identity naming the shell and the profile it would run under, so
//! matching that against what a person wrote would mean no `bash` rule ever
//! fires. The target is therefore reduced once more before the patterns see it,
//! and each permission category reduces its own way.
//!
//! Deliberately separate from [`crate::prompt::TargetDisplay`], which answers
//! the neighbouring question of what a person is shown. The two agree for
//! paths and part ways for commands: a person reads the command in the
//! directory it runs in, and a rule is matched against the command alone.

use trogonai_harness_contracts::{RuleDecision, command_from_permission_identity};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::grant::BashTarget;
use crate::prompt::TargetDisplay;
use crate::rule::{PermissionName, PermissionRule, PermissionRuleSet, PermissionSubject, WEB_FETCH_PERMISSION};
use crate::target::{CallTarget, TargetKind};

mod constants;
use constants::{SANDBOX_PERMISSION, SHELL_PERMISSION};

/// What a rule's pattern is matched against for one target of one call.
///
/// A value rather than a `&str` because it is not the target and must not be
/// mistaken for one: a grant stored from this string would be scoped to a
/// relative path or to a command stripped of the shell it ran under, and either
/// is a wider approval than the one that was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleMatchPattern(String);

impl RuleMatchPattern {
    /// How this target is spelled where the user's rules can match it.
    ///
    /// A domain is matched verbatim, because that is already how a `web_fetch`
    /// rule is written. A shell target drops the directory prefix and the
    /// encoded environment, leaving the command. A sandbox widening drops the
    /// encoded environment and keeps the rest, because it carries no directory
    /// prefix to drop. Everything else is spelled the way it is shown.
    #[must_use]
    pub fn for_target(
        root: &WorkspaceRoot,
        tool: &impl PermissionSubject,
        target: &CallTarget,
        kind: TargetKind,
    ) -> Self {
        let permission = PermissionName::for_tool(tool);
        match permission.as_str() {
            WEB_FETCH_PERMISSION => Self(target.as_str().to_owned()),
            SHELL_PERMISSION => {
                Self(command_from_permission_identity(BashTarget::new(target.as_str()).grant_pattern()).to_owned())
            }
            SANDBOX_PERMISSION => Self(command_from_permission_identity(target.as_str()).to_owned()),
            _ => Self(TargetDisplay::for_policy(root, target, kind).as_str().to_owned()),
        }
    }

    /// The text to match.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What the stored rules say about one tool touching one target.
///
/// [`RuleDecision::None`] is the answer when no rule speaks, which is a
/// different thing from a rule that says to ask: the first leaves the call to
/// the rest of the ladder and the second settles that a person has to answer.
#[must_use]
pub fn rule_decision_for(
    rules: &PermissionRuleSet,
    root: &WorkspaceRoot,
    tool: &impl PermissionSubject,
    target: &CallTarget,
    kind: TargetKind,
) -> RuleDecision {
    rule_for(rules, root, tool, target, kind).map_or(RuleDecision::None, PermissionRule::decision)
}

/// The stored rule that decides one tool touching one target, so a refusal can name it.
#[must_use]
pub fn rule_for<'rules>(
    rules: &'rules PermissionRuleSet,
    root: &WorkspaceRoot,
    tool: &impl PermissionSubject,
    target: &CallTarget,
    kind: TargetKind,
) -> Option<&'rules PermissionRule> {
    rules.rule_for_tool(tool, RuleMatchPattern::for_target(root, tool, target, kind).as_str())
}

#[cfg(test)]
mod tests;
