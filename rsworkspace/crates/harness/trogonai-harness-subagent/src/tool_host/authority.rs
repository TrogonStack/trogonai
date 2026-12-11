//! Which of the host's tools a subagent tree is allowed to be told about.
//!
//! The order of the two filters does not matter, because neither can put a name
//! back. What matters is that they run before [`HostAuthority::capture`] rather
//! than after it: the capture hashes what it is given into a generation, so a
//! tool filtered out afterwards would leave two different authorities claiming
//! the same generation.

use trogonai_harness_permissions::PermissionRuleSet;
use trogonai_harness_tooling::modes::{Modes, ReadOnlyTools};
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_types::{ModeId, ToolName};

use crate::authority::{HostAuthority, HostAuthorityInput};

/// How much of the tool list the mode a person is working in leaves reachable.
#[derive(Debug, Clone, Copy)]
pub enum ModePolicy<'modes> {
    /// No mode is narrowing anything.
    Full,
    /// This mode, out of these, is.
    Active {
        /// Every mode configured for the session.
        modes: &'modes Modes,
        /// The one the session is currently in.
        id: &'modes ModeId,
    },
}

impl ModePolicy<'_> {
    /// Whether this policy lets a call to `name` through.
    #[must_use]
    pub fn allows(self, tools: &Registry, name: &ToolName) -> bool {
        match self {
            Self::Full => true,
            Self::Active { modes, id } => modes.admits(tools, id, name),
        }
    }

    /// The tools a read-only mode admits, which is what a child narrowed to
    /// reading may keep.
    ///
    /// No mode configured means nobody said which tools read, so none do.
    #[must_use]
    pub fn read_only_tools(self) -> ReadOnlyTools {
        match self {
            Self::Full => ReadOnlyTools::none(),
            Self::Active { modes, .. } => modes.read_only_tools().clone(),
        }
    }
}

/// What the host can currently do, and how much of it the mode leaves.
#[derive(Debug, Clone, Copy)]
pub struct CapabilityPolicy<'policy> {
    /// Every tool the process registered.
    pub tools: &'policy Registry,
    /// The mode narrowing them.
    pub mode: ModePolicy<'policy>,
}

/// Everything a capture needs that a policy does not decide.
///
/// This is [`HostAuthorityInput`] without its tool list, because the tool list
/// is the one thing [`capture_host_authority`] works out for itself. Handing the
/// input type in whole would mean a field whose value is discarded, which reads
/// as though a caller could influence it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCapabilities {
    /// The integration tools the tree may call.
    pub integrations: Vec<ToolName>,
    /// The rules configured for the session.
    pub rules: PermissionRuleSet,
    /// What the user already approved this session.
    pub grants: trogonai_harness_permissions::SessionGrants,
    /// The rules a person confirmed during the session.
    pub permission_state: trogonai_harness_permissions::SessionPermissions,
    /// What the tree can see of MCP, where it can see any of it.
    pub mcp_view: Option<trogonai_harness_mcp::access_policy::View>,
}

/// Freezes the host's authority, keeping only the tools this policy reaches.
///
/// A tool survives when the mode admits it and the rules leave it at least one
/// reachable target. A rule that denies every target of a tool removes the tool
/// rather than advertising something that would always be refused.
///
/// It also carries the set the session's read-only mode admits, so a child
/// narrowed to reading keeps exactly what plan mode would. That set is named
/// by the host rather than derived from each tool's declared risk, because a
/// tool that happens not to write is not thereby one reading was promised.
#[must_use]
pub fn capture_host_authority(policy: CapabilityPolicy<'_>, capabilities: HostCapabilities) -> HostAuthority {
    HostAuthority::capture(HostAuthorityInput {
        tools: admitted_tool_names(policy, &capabilities.rules),
        integrations: capabilities.integrations,
        rules: capabilities.rules,
        grants: capabilities.grants,
        permission_state: capabilities.permission_state,
        mcp_view: capabilities.mcp_view,
    })
    .reading_through(policy.mode.read_only_tools())
}

/// The tools this policy leaves reachable under these rules, in advertised order.
///
/// Split out of [`capture_host_authority`] because a capture keeps its list to
/// itself: the filtering is the part with behavior worth reading, and the part
/// worth asserting on.
#[must_use]
pub fn admitted_tool_names(policy: CapabilityPolicy<'_>, rules: &PermissionRuleSet) -> Vec<ToolName> {
    policy
        .tools
        .tools()
        .map(|tool| tool.spec())
        .filter(|spec| policy.mode.allows(policy.tools, &spec.name))
        .filter(|spec| !rules.denies_all_targets_for_tool(*spec))
        .map(|spec| spec.name.clone())
        .collect()
}

#[cfg(test)]
mod tests;
