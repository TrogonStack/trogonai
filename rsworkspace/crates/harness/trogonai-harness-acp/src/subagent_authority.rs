//! What the host currently holds for a subagent tree to inherit.

use std::rc::Rc;

use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_mcp::server_runtime::access_view::Viewer;
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError, HostResolver};
use trogonai_harness_subagent::tool_host::authority::{
    CapabilityPolicy, HostCapabilities, ModePolicy, capture_host_authority,
};
use trogonai_harness_types::{SessionId, ToolName};

use crate::active_session::ActiveSessionState;
use crate::prompt::mcp_runtime_adapter::RuleRevocation;

fn mcp_features_tool_name() -> ToolName {
    ToolName::new(trogonai_harness_tooling::mcp_features::MCP_FEATURES)
        .expect("the shipped `mcp_features` name is a valid tool name")
}

/// [`HostResolver`] over one connection's active session.
///
/// A new one is handed to the subagent host each time a root session starts
/// hosting a tree, holding the same clones a turn itself runs with.
pub struct SubagentAuthority<Transport> {
    cfg: Rc<LaunchConfig<Transport>>,
    session: ActiveSessionState,
}

impl<Transport> SubagentAuthority<Transport> {
    /// Resolves authority for `session`, reading tools and mode through `cfg`.
    #[must_use]
    pub const fn new(cfg: Rc<LaunchConfig<Transport>>, session: ActiveSessionState) -> Self {
        Self { cfg, session }
    }
}

impl<Transport> HostResolver for SubagentAuthority<Transport> {
    fn resolve(&self, root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        if self.session.session_id != *root_id {
            return Err(HostResolveError::Unavailable);
        }

        let settings = self.session.settings();
        let mode = settings.mode.clone();
        let rules = settings.permission_rules.clone();
        let grants = settings.session_grants.clone();
        drop(settings);

        let (integrations, mcp_view) = {
            let facts = self.session.mcp.facts();
            match facts.catalog.as_ref() {
                Some(catalog) => {
                    let hidden = crate::prompt_hooks::hidden_tool_names(&self.session);
                    let revoked = RuleRevocation {
                        rules: &rules,
                        hidden: &hidden,
                    };
                    let integrations = catalog
                        .tool_names(&revoked)
                        .into_iter()
                        .filter_map(|name| ToolName::new(name).ok())
                        .collect();
                    let mcp_features = mcp_features_tool_name();
                    let features_visible = self
                        .cfg
                        .mode_registry
                        .admits(self.cfg.active_tools(), &mode, &mcp_features)
                        && !rules.denies_all_targets_for_tool(&mcp_features);
                    let viewer = Viewer {
                        owner_id: root_id.as_str(),
                        parent_id: root_id.as_str(),
                        features_visible,
                    };
                    (integrations, Some(catalog.access_view(viewer, &revoked)))
                }
                None => (Vec::new(), None),
            }
        };

        let permission_state = self.session.runtime.borrow().permissions().clone();

        let policy = CapabilityPolicy {
            tools: self.cfg.active_tools(),
            mode: ModePolicy::Active {
                modes: &self.cfg.mode_registry,
                id: &mode,
            },
        };
        let capabilities = HostCapabilities {
            integrations,
            rules,
            grants,
            permission_state,
            mcp_view,
        };
        Ok(capture_host_authority(policy, capabilities))
    }
}

#[cfg(test)]
mod tests;
