//! What a caller captured about MCP, checked against what is true now.
//!
//! A view carries identities and nothing else: no clients, no transports, no
//! credentials, no mutable catalog.

use std::num::NonZeroU64;

use sha2::{Digest as _, Sha256};

use crate::contract::{ConfigScope, ConfigSource};

/// One tool a caller could see, and the server it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolIdentity {
    /// What the tool is called.
    pub name: String,
    /// The server that publishes it.
    pub server_name: String,
}

/// One server a caller could see, and every revision that can invalidate it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerIdentity {
    /// Distinguishes a removed server from a later server with the same name.
    pub authority_id: u64,
    /// What the server is called.
    pub name: String,
    /// Which product surface configured it.
    pub source: ConfigSource,
    /// How long the configuration is meant to last.
    pub scope: ConfigScope,
    /// Bumped whenever the connection is replaced.
    pub connection_generation: u64,
    /// Bumped whenever the tool catalog is replaced.
    pub catalog_generation: u64,
    /// Bumped whenever the credentials are replaced.
    pub auth_generation: u64,
}

/// The MCP authority one consumer holds, frozen at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// Bumped whenever the runtime itself is replaced.
    pub runtime_generation: u64,
    /// Who the authority belongs to.
    pub owner_id: String,
    /// Who delegated it.
    pub parent_id: String,
    /// Whether MCP features other than tools are visible at all.
    pub features_visible: bool,
    /// Every server the owner could see.
    pub servers: Vec<ServerIdentity>,
    /// Every tool the owner could see.
    pub tools: Vec<ToolIdentity>,
}

impl View {
    /// Finds the server called `name`.
    #[must_use]
    pub fn server(&self, name: &str) -> Option<&ServerIdentity> {
        self.servers.iter().find(|candidate| candidate.name == name)
    }

    /// Finds the tool called `name`.
    #[must_use]
    pub fn tool(&self, name: &str) -> Option<&ToolIdentity> {
        self.tools.iter().find(|candidate| candidate.name == name)
    }
}

/// What a caller is trying to reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'name> {
    /// One named tool.
    Tool(&'name str),
    /// Any tool belonging to one named server.
    ToolServer(&'name str),
    /// A non-tool feature of one named server.
    FeatureServer(&'name str),
}

/// Whether a call proceeds, and what stopped it when it does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The two views agree; the call proceeds.
    Allow,
    /// The authority belongs to somebody else now.
    RejectOwner,
    /// The runtime has been replaced since the authority was captured.
    RejectRuntimeGeneration,
    /// The server is gone, or is configured differently now.
    RejectServer,
    /// The server has been reconnected, re-catalogued or re-authenticated.
    RejectServerGeneration,
    /// The tool is gone, or belongs to a different server now.
    RejectTool,
    /// Non-tool features are not visible to this caller.
    RejectFeatures,
}

/// A stable witness for exactly the authority that can affect MCP access.
///
/// Child lifecycle revisions are deliberately left out. Ownership,
/// permission-filtered visibility, and every runtime, catalog and auth
/// revision are in.
#[must_use]
pub fn authority_generation(view: &View) -> NonZeroU64 {
    let mut hash = Sha256::new();
    hash.update(b"trogonai.mcp.access-authority.v1\x00");
    hash_u64(&mut hash, view.runtime_generation);
    hash_string(&mut hash, &view.owner_id);
    hash_string(&mut hash, &view.parent_id);
    hash_u64(&mut hash, u64::from(view.features_visible));
    for server in &view.servers {
        hash_u64(&mut hash, server.authority_id);
        hash_string(&mut hash, &server.name);
        hash_u64(&mut hash, source_ordinal(server.source));
        hash_u64(&mut hash, scope_ordinal(server.scope));
        hash_u64(&mut hash, server.connection_generation);
        hash_u64(&mut hash, server.catalog_generation);
        hash_u64(&mut hash, server.auth_generation);
    }
    for tool in &view.tools {
        hash_string(&mut hash, &tool.name);
        hash_string(&mut hash, &tool.server_name);
    }
    let digest = hash.finalize();
    let leading: [u8; 8] = digest[..8].try_into().expect("a digest is 32 bytes long");
    NonZeroU64::new(u64::from_le_bytes(leading)).unwrap_or(NonZeroU64::MIN)
}

const fn source_ordinal(source: ConfigSource) -> u64 {
    match source {
        ConfigSource::Profile => 0,
        ConfigSource::Acp => 1,
        ConfigSource::Workspace => 2,
    }
}

const fn scope_ordinal(scope: ConfigScope) -> u64 {
    match scope {
        ConfigScope::Profile => 0,
        ConfigScope::AcpSession => 1,
        ConfigScope::Workspace => 2,
    }
}

fn hash_string(hash: &mut Sha256, value: &str) {
    hash_u64(hash, value.len() as u64);
    hash.update(value.as_bytes());
}

fn hash_u64(hash: &mut Sha256, value: u64) {
    hash.update(value.to_le_bytes());
}

/// Decides whether a caller holding `captured` may reach `target` now.
#[must_use]
pub fn authorize(captured: &View, live: &View, target: Target<'_>) -> Decision {
    if captured.owner_id != live.owner_id || captured.parent_id != live.parent_id {
        return Decision::RejectOwner;
    }
    if captured.runtime_generation == 0 || captured.runtime_generation != live.runtime_generation {
        return Decision::RejectRuntimeGeneration;
    }
    let server_name = match target {
        Target::Tool(name) => match captured.tool(name) {
            Some(tool) => tool.server_name.as_str(),
            None => return Decision::RejectTool,
        },
        Target::ToolServer(name) => name,
        Target::FeatureServer(name) => {
            if !captured.features_visible || !live.features_visible {
                return Decision::RejectFeatures;
            }
            name
        }
    };
    let (Some(captured_server), Some(live_server)) = (captured.server(server_name), live.server(server_name)) else {
        return Decision::RejectServer;
    };
    if captured_server.source != live_server.source || captured_server.scope != live_server.scope {
        return Decision::RejectServer;
    }
    if captured_server.authority_id != live_server.authority_id
        || captured_server.connection_generation != live_server.connection_generation
        || captured_server.catalog_generation != live_server.catalog_generation
        || captured_server.auth_generation != live_server.auth_generation
    {
        return Decision::RejectServerGeneration;
    }
    match target {
        Target::Tool(name) => {
            let Some(live_tool) = live.tool(name) else {
                return Decision::RejectTool;
            };
            if live_tool.server_name != server_name {
                return Decision::RejectTool;
            }
        }
        Target::ToolServer(_) => {
            for tool in &captured.tools {
                if tool.server_name != server_name {
                    continue;
                }
                if let Some(live_tool) = live.tool(&tool.name)
                    && live_tool.server_name == server_name
                {
                    return Decision::Allow;
                }
            }
            return Decision::RejectTool;
        }
        Target::FeatureServer(_) => {}
    }
    Decision::Allow
}

#[cfg(test)]
mod tests;
