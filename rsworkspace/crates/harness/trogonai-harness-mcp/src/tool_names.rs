//! Session-stable names for published MCP tools.

use std::collections::HashMap;
use std::sync::Mutex;

use thiserror::Error;

pub use crate::server_runtime::published_tools::{
    MAX_TOOL_NAME_BYTES, is_identifier_byte, matches_server, tool_tags as tags_for,
};
use crate::server_runtime::published_tools::{ReservedToolNames, base_tool_name, candidate_with_suffix};

mod constants;
use constants::MAX_ALIASES;

/// Why a stable alias could not be assigned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum ToolNameError {
    /// The session alias table is full.
    #[error("too many MCP tool aliases")]
    LimitExceeded,
}

/// One alias authority for a session.
///
/// Concurrent startup, refresh, and recovery share this assignment; published
/// catalogs never own the reservation storage.
pub struct Registry {
    inner: Mutex<RegistryInner>,
}

struct RegistryInner {
    by_identity: HashMap<String, String>,
    aliases: HashMap<String, String>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(RegistryInner {
                by_identity: HashMap::new(),
                aliases: HashMap::new(),
            }),
        }
    }

    /// Which server published the tool that answers to `alias`.
    #[must_use]
    pub fn server_name(&self, alias: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .aliases
            .get(alias)
            .cloned()
    }

    /// Returns a stable alias for one server tool.
    ///
    /// The same server and tool always receive the same alias for the life of
    /// this registry, even across catalog refreshes.
    ///
    /// # Errors
    ///
    /// [`ToolNameError::LimitExceeded`] when the registry cannot hold another
    /// distinct tool identity.
    pub fn name(&self, server: &str, tool: &str, reserved: &dyn ReservedToolNames) -> Result<String, ToolNameError> {
        let identity = format!("{}:{server}{tool}", server.len());
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = inner.by_identity.get(&identity) {
            return Ok(existing.clone());
        }
        if inner.by_identity.len() >= MAX_ALIASES {
            return Err(ToolNameError::LimitExceeded);
        }

        let base = base_tool_name(server, tool);
        let mut suffix = None;
        loop {
            let candidate = candidate_with_suffix(&base, suffix);
            if reserved.is_reserved(&candidate) || inner.aliases.contains_key(&candidate) {
                suffix = Some(suffix.map_or(2, |index| index + 1));
                continue;
            }
            let server_name = server.to_owned();
            inner.by_identity.insert(identity, candidate.clone());
            inner.aliases.insert(candidate.clone(), server_name);
            return Ok(candidate);
        }
    }
}

#[cfg(test)]
struct NoReserved;

#[cfg(test)]
impl ReservedToolNames for NoReserved {
    fn is_reserved(&self, _name: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests;
