//! Finding a server, and finding the tool a name refers to.
//!
//! Tool names carry the server they came from, but the catalogs are held per
//! server, so answering "what does this name refer to" means walking the
//! servers. Which servers may answer depends on what the name is wanted for:
//! listing a tool is only honest about a server that is answering, while
//! calling one has to include a server that has just failed, because the call
//! is what will find out whether it recovered.

use crate::access_policy::Target;
use crate::runtime::Access;
use crate::server_runtime::access_guard::OperationAccessGuard;
use crate::server_runtime::catalog::{McpTool, ServerState};
pub use crate::server_runtime::catalog_identity::find_server;
use crate::server_runtime::catalog_identity::server_catalog_available;
use crate::server_runtime::server::McpServer;

/// The server a tool name resolved to, and the entry it resolved to.
#[derive(Clone, Copy, Debug)]
pub struct FoundTool<'servers> {
    /// The server publishing it.
    pub server: &'servers McpServer,
    /// The catalog entry the name refers to.
    pub tool: &'servers McpTool,
}

/// What a tool name is being resolved for.
///
/// It is one question with two answers: which servers count as still offering what they
/// published.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reach {
    /// Only a server that is answering right now.
    Listable,
    /// A server that is answering, or one whose last attempt failed, because
    /// calling it is how the next attempt is made.
    Callable,
}

impl Reach {
    /// Whether a server in this state may answer for a name.
    #[must_use]
    pub const fn admits(self, state: ServerState) -> bool {
        match self {
            Self::Listable => matches!(state, ServerState::Ready),
            Self::Callable => matches!(state, ServerState::Ready | ServerState::Failed),
        }
    }
}

/// What a published tool name refers to, when anything still does.
///
/// Nothing refers to anything while discovery is running: the catalogs are
/// half built, and a name missing from them does not mean it is not coming.
///
/// The servers are walked as an iterator rather than read out of a slice,
/// because a caller that pairs each server with whatever is watching it has no
/// slice of bare servers to hand over.
#[must_use]
pub fn lookup_tool<'servers>(
    servers: impl IntoIterator<Item = &'servers McpServer>,
    name: &str,
    reach: Reach,
    discovering: bool,
) -> Option<FoundTool<'servers>> {
    if discovering {
        return None;
    }
    servers
        .into_iter()
        .filter(|server| reach.admits(server.state) && server_catalog_available(server))
        .find_map(|server| {
            server
                .connection
                .tool_catalog
                .tools
                .iter()
                .find(|tool| tool.prefixed_name == name)
                .map(|tool| FoundTool { server, tool })
        })
}

/// Whether a name refers to a tool this caller may call, given whatever
/// answers what is published.
///
/// The authority is checked twice: once before the catalogs are read and once
/// after. A caller whose grant is withdrawn while the catalogs are being walked
/// is told the tool is not there, because by the time the answer is given it is
/// not there for them.
///
/// `lookup` is a closure rather than the servers themselves because the two
/// authority checks are `await`s and the catalog walk between them is not. A
/// caller holding the servers behind a lock it must not hold across an await
/// passes a closure over its own snapshot; a caller holding the servers
/// outright passes one over them. Either way the double-authorize rule is
/// written once, here.
#[must_use]
pub async fn has_tool_where(
    lookup: impl FnOnce(&str) -> bool,
    name: &str,
    access: Access<'_>,
    runtime_generation: u64,
    discovering: bool,
) -> bool {
    if discovering {
        return false;
    }
    let Ok(mut guard) = OperationAccessGuard::new(access, runtime_generation).await else {
        return false;
    };
    if !guard.allows(Target::Tool(name)) {
        return false;
    }
    if !lookup(name) {
        return false;
    }
    guard.refresh_and_authorize(Target::Tool(name)).await.is_ok()
}

/// Whether a name refers to a tool this caller may call.
#[must_use]
pub async fn has_tool_with_access(
    servers: &[McpServer],
    name: &str,
    access: Access<'_>,
    runtime_generation: u64,
    discovering: bool,
) -> bool {
    has_tool_where(
        |name| lookup_tool(servers, name, Reach::Callable, discovering).is_some(),
        name,
        access,
        runtime_generation,
        discovering,
    )
    .await
}

/// Whether a name refers to a tool at all.
#[must_use]
pub async fn has_tool(servers: &[McpServer], name: &str, runtime_generation: u64, discovering: bool) -> bool {
    has_tool_with_access(servers, name, Access::Unrestricted, runtime_generation, discovering).await
}

#[cfg(test)]
mod tests;
