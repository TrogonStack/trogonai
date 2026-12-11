//! The set of callable tools.

use std::collections::BTreeMap;
use std::sync::Arc;

use trogonai_harness_contracts::Tool;
use trogonai_harness_types::{ToolCall, ToolName};

/// A rejected registration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// Two tools claimed the same name.
    ///
    /// Rejected rather than resolved by insertion order: a silently shadowed tool
    /// is a change in what the model can do, and MCP servers can introduce
    /// collisions the user did not write.
    #[error("tool {0} is already registered")]
    DuplicateName(ToolName),
}

/// Every tool available to a turn.
///
/// Ordered by name so the advertised tool list, and therefore the prompt prefix,
/// is byte-identical across runs. That determinism is what makes provider prompt
/// caching effective and makes a replayed session reproduce.
#[derive(Default, Clone)]
pub struct Registry {
    tools: BTreeMap<ToolName, Arc<dyn Tool>>,
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a tool, refusing to shadow an existing name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<(), RegistryError> {
        let name = tool.spec().name.clone();
        if self.tools.contains_key(&name) {
            return Err(RegistryError::DuplicateName(name));
        }
        self.tools.insert(name, tool);
        Ok(())
    }

    /// Takes the tool named `name` out, returning it.
    ///
    /// For a composition root that serves a name another way: it removes the
    /// tool it is replacing and registers the replacement, so the swap is a
    /// decision written down rather than a shadowing [`Self::register`] would
    /// refuse. Order is by name, so the replacement is advertised where the
    /// original was.
    pub fn remove(&mut self, name: &ToolName) -> Option<Arc<dyn Tool>> {
        self.tools.remove(name)
    }

    /// Adds a tool, returning the registry, for chained setup.
    pub fn with(mut self, tool: Arc<dyn Tool>) -> Result<Self, RegistryError> {
        self.register(tool)?;
        Ok(self)
    }

    /// Looks up a tool by the name the model used.
    #[must_use]
    pub fn get(&self, name: &ToolName) -> Option<&Arc<dyn Tool>> {
        self.tools.get(name)
    }

    /// Whether the tool registered under this name declares its calls a change to a file.
    ///
    /// The declaration is the only thing that makes a call a file mutation. A tool's name
    /// says nothing either way: a host tool may declare an edit under any name, and a tool
    /// that happens to be called `write_file` without declaring one is an ordinary call.
    #[must_use]
    pub fn declares_file_mutation(&self, name: &ToolName) -> bool {
        self.get(name).is_some_and(|tool| tool.file_mutation().is_some())
    }

    /// Makes a local call explicit before it is stored or admitted.
    ///
    /// Provider-executed and malformed calls retain their original evidence.
    #[must_use]
    pub fn canonical_call(&self, call: &ToolCall) -> Option<ToolCall> {
        if !matches!(call.provenance, trogonai_harness_types::chat::Provenance::Local)
            || !call.arguments_are_wellformed()
        {
            return None;
        }
        let arguments = serde_json::from_str(&call.arguments_json).ok()?;
        let canonical = self.get(&call.name)?.canonical_arguments(&arguments)?;
        if canonical == arguments {
            return None;
        }
        let mut normalized = call.clone();
        normalized.arguments_json = serde_json::to_string(&canonical).ok()?;
        Some(normalized)
    }

    /// How many tools are registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Whether no tools are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Every registered name, in advertised order.
    pub fn names(&self) -> impl Iterator<Item = &ToolName> {
        self.tools.keys()
    }

    /// Every registered tool, in advertised order.
    ///
    /// Unfiltered on purpose: this is the set that was registered, not the set a
    /// particular host and policy would advertise. A caller rendering progress
    /// has to recognise a label from a tool it would never offer again.
    pub fn tools(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.tools.values()
    }
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .finish()
    }
}
