//! What the servers published, kept as an answer rather than as the servers.
//!
//! Nothing here runs on a thread, so the port's runtime is held exclusively
//! for the length of a call instead. A reader that must not wait therefore
//! cannot read the servers at all; it reads this, taken from them while the
//! runtime was in hand. What it stores is only what the three reference
//! readers actually walk: each server's identity, whether it is answering,
//! whether its catalog may be served, whether it offers anything besides
//! tools, and the names it published.

use serde::Deserialize;

use crate::access_policy::{ServerIdentity, ToolIdentity, View};
use crate::server_runtime::catalog::{DiscoveryState, ServerState};
use crate::server_runtime::catalog_identity::server_catalog_available;
use crate::server_runtime::lookup::Reach;
use crate::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use crate::server_runtime::server::McpServer;
use crate::server_runtime::view_subject::{RevokedTools, Viewer};

/// One server, as much of it as a reader that cannot wait needs.
#[derive(Clone, Debug)]
pub struct SnapshotServer {
    /// What an authority captured against this server is stamped with.
    pub identity: ServerIdentity,
    /// Where the server stood.
    pub state: ServerState,
    /// Whether it was part of the published roster rather than retiring or
    /// still starting.
    pub published: bool,
    /// Whether its catalog still belonged to the identity then authenticated.
    pub catalog_available: bool,
    /// Whether it offered resources, prompts or completion.
    pub exposes_features: bool,
    /// Every tool it published, before any revocation is applied.
    pub tools: Vec<SnapshotTool>,
}

/// One published tool, as much of it as a reader that cannot wait needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotTool {
    /// What the model is shown, server included.
    pub name: String,
    /// What the server calls it.
    pub original_name: String,
    /// A display name, when the server offered one.
    pub title: Option<String>,
    /// Annotations the server offered, as the JSON it sent.
    pub annotations_json: Option<String>,
}

/// The annotations that say whether a call can be made twice.
///
/// Both are hints from a server this session does not control, so they are
/// read only where a person has already asked for the call to run again.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RepeatHints {
    read_only_hint: bool,
    idempotent_hint: bool,
}

impl SnapshotTool {
    /// Whether the server says a second call with the same arguments has no
    /// further effect: the tool only reads, or it is idempotent.
    #[must_use]
    pub fn repeats_safely(&self) -> bool {
        let hints = self
            .annotations_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<RepeatHints>(json).ok())
            .unwrap_or_default();
        hints.read_only_hint || hints.idempotent_hint
    }
}

impl SnapshotServer {
    fn of(server: &McpServer) -> Self {
        Self {
            identity: ServerIdentity {
                authority_id: server.authority.id(),
                name: server.config.name.clone(),
                source: server.config.source,
                scope: server.config.scope,
                connection_generation: server.connection_generation,
                catalog_generation: server.catalog_generation,
                auth_generation: server.auth_generation,
            },
            state: server.state,
            published: server.is_published(),
            catalog_available: server_catalog_available(server),
            exposes_features: server.connection.capabilities.exposes_features(),
            tools: server
                .connection
                .tool_catalog
                .tools
                .iter()
                .map(|tool| SnapshotTool {
                    name: tool.prefixed_name.clone(),
                    original_name: tool.original_name.clone(),
                    title: tool.title.clone(),
                    annotations_json: tool.annotations_json.clone(),
                })
                .collect(),
        }
    }
}

/// Every server's catalog as it stood at one moment.
#[derive(Clone, Debug, Default)]
pub struct CatalogSnapshot {
    runtime_generation: u64,
    discovering: bool,
    servers: Vec<SnapshotServer>,
}

impl CatalogSnapshot {
    /// The catalogs a runtime holds right now.
    #[must_use]
    pub fn of(runtime: &McpRuntime) -> Self {
        Self::of_servers(
            &runtime.servers,
            runtime.generation().get(),
            runtime.discovery == DiscoveryState::Loading,
        )
    }

    /// The catalogs a set of servers holds, for a caller that has the servers
    /// but not the runtime around them.
    #[must_use]
    pub fn of_servers(servers: &[McpServer], runtime_generation: u64, discovering: bool) -> Self {
        Self {
            runtime_generation,
            discovering,
            servers: servers.iter().map(SnapshotServer::of).collect(),
        }
    }

    /// Withdraws a retired authority while its concrete borrower still owns it.
    pub fn withdraw_authority(&mut self, authority_id: u64) {
        for server in &mut self.servers {
            if server.identity.authority_id == authority_id {
                server.published = false;
            }
        }
    }

    /// Which runtime this was taken from.
    #[must_use]
    pub const fn runtime_generation(&self) -> u64 {
        self.runtime_generation
    }

    /// Whether a discovery pass was still building the catalogs.
    #[must_use]
    pub const fn discovering(&self) -> bool {
        self.discovering
    }

    /// Every server this was taken from.
    #[must_use]
    pub fn servers(&self) -> &[SnapshotServer] {
        &self.servers
    }

    /// Whether a name referred to a tool a server in an admitted state
    /// published.
    ///
    /// Nothing refers to anything while discovery is running, exactly as
    /// [`crate::server_runtime::lookup::lookup_tool`] answers nothing then:
    /// the catalogs are half built, and a name missing from them does not mean
    /// it is not coming.
    #[must_use]
    pub fn has_tool(&self, name: &str, reach: Reach) -> bool {
        if self.discovering {
            return false;
        }
        self.servers.iter().any(|server| {
            reach.admits(server.state) && server.catalog_available && server.tools.iter().any(|tool| tool.name == name)
        })
    }

    /// The server and tool a published name referred to, the way
    /// `lookupCallableTool` finds them.
    #[must_use]
    pub fn published_tool(&self, name: &str) -> Option<(&SnapshotServer, &SnapshotTool)> {
        self.servers
            .iter()
            .filter(|server| server.published && Reach::Callable.admits(server.state) && server.catalog_available)
            .find_map(|server| {
                server
                    .tools
                    .iter()
                    .find(|tool| tool.name == name)
                    .map(|tool| (server, tool))
            })
    }

    /// The name a server's own `original` tool is published under, so a
    /// caller that knows the server and tool need not guess the prefixing.
    #[must_use]
    pub fn published_name(&self, server: &str, original: &str) -> Option<&str> {
        self.servers
            .iter()
            .filter(|snapshot| snapshot.identity.name == server)
            .flat_map(|snapshot| snapshot.tools.iter())
            .find(|tool| tool.original_name == original)
            .map(|tool| tool.name.as_str())
    }

    /// Every tool name a caller may call, the way `snapshotToolNames` names
    /// them.
    #[must_use]
    pub fn tool_names(&self, revoked: &dyn RevokedTools) -> Vec<String> {
        if self.discovering {
            return Vec::new();
        }
        self.servers
            .iter()
            .filter(|server| server.state == ServerState::Ready && server.catalog_available)
            .flat_map(|server| server.tools.iter())
            .filter(|tool| !revoked.revoked(&tool.name))
            .map(|tool| tool.name.clone())
            .collect()
    }

    /// The authority a caller holds over MCP, the way `snapshotAccessView`
    /// freezes it.
    ///
    /// A discovery pass still running does not empty this, because the
    /// reference does not check it here either: an authority is captured
    /// against whatever was published when it was taken.
    #[must_use]
    pub fn access_view(&self, viewer: Viewer<'_>, revoked: &dyn RevokedTools) -> View {
        let mut identities = Vec::new();
        let mut tools = Vec::new();
        for server in &self.servers {
            if server.state != ServerState::Ready {
                continue;
            }
            let first_tool = tools.len();
            if server.catalog_available {
                for tool in &server.tools {
                    if revoked.revoked(&tool.name) {
                        continue;
                    }
                    tools.push(ToolIdentity {
                        name: tool.name.clone(),
                        server_name: server.identity.name.clone(),
                    });
                }
            }
            let admits_tools = tools.len() != first_tool;
            let admits_features = viewer.features_visible && server.exposes_features;
            if !admits_tools && !admits_features {
                continue;
            }
            identities.push(server.identity.clone());
        }
        View {
            runtime_generation: self.runtime_generation,
            owner_id: viewer.owner_id.to_owned(),
            parent_id: viewer.parent_id.to_owned(),
            features_visible: viewer.features_visible,
            servers: identities,
            tools,
        }
    }
}

#[cfg(test)]
mod tests;
