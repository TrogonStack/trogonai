//! Which tools the model is told about.

use trogonai_harness_contracts::{PermissionMode, RuleDecision, ToolAdvertisement, ToolSpec};

use crate::rule::{PermissionName, PermissionRuleSet};

/// Reads the user's rules as an answer to "should the model see this tool".
///
/// Holds the rule set rather than borrowing it because the projection outlives
/// any single turn: the advertised list is rebuilt every request, and threading a
/// lifetime through the registry for a `Vec` of small strings buys nothing.
#[derive(Debug, Clone, Default)]
pub struct RuleProjection {
    rules: PermissionRuleSet,
}

impl RuleProjection {
    /// Projects through these rules.
    #[must_use]
    pub fn new(rules: PermissionRuleSet) -> Self {
        Self { rules }
    }

    /// The rules being read.
    #[must_use]
    pub fn rules(&self) -> &PermissionRuleSet {
        &self.rules
    }
}

impl ToolAdvertisement for RuleProjection {
    /// Hides a tool only when no target could ever get through.
    ///
    /// A tool with some allowed targets stays advertised even in [`Ask`] mode,
    /// because the refusal it may get is information the model can act on, while
    /// an absent tool is an ability it cannot know it lost. Yolo consults nothing:
    /// the rules do not apply, so reading them would hide a tool that will in fact
    /// run.
    ///
    /// [`Ask`]: PermissionMode::Ask
    fn advertises(&self, spec: &ToolSpec, mode: PermissionMode) -> bool {
        match mode {
            PermissionMode::Yolo => true,
            PermissionMode::Ask | PermissionMode::Auto => !self.rules.denies_all_targets_for_tool(&spec.name),
        }
    }

    /// Hides a provider-executed tool that any rule has not already settled.
    ///
    /// The tool's own name doubles as the target pattern, because the provider
    /// owns the call and the runtime never sees its arguments: there is no path, no
    /// command and no domain to match a narrower rule against.
    fn advertises_provider_executed(&self, spec: &ToolSpec, mode: PermissionMode) -> bool {
        if !self.advertises(spec, mode) {
            return false;
        }
        if mode == PermissionMode::Yolo {
            return true;
        }
        let permission = PermissionName::for_tool(&spec.name);
        matches!(
            self.rules
                .decision_for(&permission, spec.name.as_str(), RuleDecision::None),
            RuleDecision::None | RuleDecision::Allow
        )
    }
}

#[cfg(test)]
mod tests;
