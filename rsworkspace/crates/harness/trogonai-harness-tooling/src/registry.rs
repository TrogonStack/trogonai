//! The set of callable tools.

use std::collections::BTreeMap;
use std::sync::Arc;

use trogonai_harness_contracts::Tool;
use trogonai_harness_types::script_tool::{LEGACY_SCRIPT_TOOL_NAME, SCRIPT_TOOL_NAME};
use trogonai_harness_types::{ToolCall, ToolName};

use crate::clamp_policy::OutputShape;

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
/// Ordered by name by default so the advertised tool list, and therefore the prompt prefix,
/// is byte-identical across runs. That determinism is what makes provider prompt
/// caching effective and makes a replayed session reproduce.
///
/// A tool may carry an [`OutputShape`] chosen by whoever composed the set. It
/// travels with the tool under its name and leaves with it on removal.
#[derive(Default, Clone)]
pub struct Registry {
    tools: BTreeMap<ToolName, Registered>,
    registration_order: Option<Vec<ToolName>>,
}

/// One registered tool and how its results are cut.
#[derive(Clone)]
struct Registered {
    tool: Arc<dyn Tool>,
    shape: Option<OutputShape>,
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty registry that advertises tools in the order the caller adds them.
    ///
    /// Use this only when the composition root supplies a stable order.
    #[must_use]
    pub fn in_registration_order() -> Self {
        Self {
            registration_order: Some(Vec::new()),
            ..Self::default()
        }
    }

    /// Adds a tool, refusing to shadow an existing name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<(), RegistryError> {
        self.insert(tool, None)
    }

    /// Adds a tool whose results are shaped by `shape`, refusing to shadow an
    /// existing name.
    pub fn register_shaped(&mut self, tool: Arc<dyn Tool>, shape: OutputShape) -> Result<(), RegistryError> {
        self.insert(tool, Some(shape))
    }

    fn insert(&mut self, tool: Arc<dyn Tool>, shape: Option<OutputShape>) -> Result<(), RegistryError> {
        let name = tool.spec().name.clone();
        if self.tools.contains_key(&name) {
            return Err(RegistryError::DuplicateName(name));
        }
        if let Some(order) = &mut self.registration_order {
            order.push(name.clone());
        }
        self.tools.insert(name, Registered { tool, shape });
        Ok(())
    }

    /// Takes the tool named `name` out, returning it.
    ///
    /// For a composition root that serves a name another way: it removes the
    /// tool it is replacing and registers the replacement, so the swap is a
    /// decision written down rather than a shadowing [`Self::register`] would
    /// refuse. With name ordering the replacement keeps its place. With
    /// registration ordering the replacement goes last.
    ///
    /// The tool's output shape leaves with it.
    pub fn remove(&mut self, name: &ToolName) -> Option<Arc<dyn Tool>> {
        let removed = self.tools.remove(name)?;
        if let Some(order) = &mut self.registration_order {
            order.retain(|entry| entry != name);
        }
        Some(removed.tool)
    }

    /// Adds a tool, returning the registry, for chained setup.
    pub fn with(mut self, tool: Arc<dyn Tool>) -> Result<Self, RegistryError> {
        self.register(tool)?;
        Ok(self)
    }

    /// Adds a tool whose results are shaped by `shape`, returning the
    /// registry, for chained setup.
    pub fn with_shaped(mut self, tool: Arc<dyn Tool>, shape: OutputShape) -> Result<Self, RegistryError> {
        self.register_shaped(tool, shape)?;
        Ok(self)
    }

    /// Looks up a tool by the name the model used.
    #[must_use]
    pub fn get(&self, name: &ToolName) -> Option<&Arc<dyn Tool>> {
        self.tools.get(name).map(|registered| &registered.tool)
    }

    /// The shape the tool named `name` uses, when its composer chose one.
    #[must_use]
    pub fn output_shape(&self, name: &ToolName) -> Option<OutputShape> {
        self.tools.get(name).and_then(|registered| registered.shape)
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
    /// A script called by its retired name becomes a call to the tool that runs it now: a model
    /// resumed from an older session still sees that name in its history, and its call works
    /// instead of costing it a refusal.
    ///
    /// Provider-executed and malformed calls retain their original evidence.
    #[must_use]
    pub fn canonical_call(&self, call: &ToolCall) -> Option<ToolCall> {
        if !matches!(call.provenance, trogonai_harness_types::chat::Provenance::Local)
            || !call.arguments_are_wellformed()
        {
            return None;
        }
        let current = self.current_name(&call.name);
        let tool = self.get(current.as_ref().unwrap_or(&call.name))?;
        let arguments = serde_json::from_str(&call.arguments_json).ok()?;
        let canonical = tool
            .canonical_arguments(&arguments)
            .filter(|canonical| *canonical != arguments);
        if current.is_none() && canonical.is_none() {
            return None;
        }
        let mut normalized = call.clone();
        if let Some(current) = current {
            normalized.name = current;
        }
        if let Some(canonical) = canonical {
            normalized.arguments_json = serde_json::to_string(&canonical).ok()?;
        }
        Some(normalized)
    }

    /// The registered name of the tool `name` used to be, when it was renamed.
    fn current_name(&self, name: &ToolName) -> Option<ToolName> {
        const CURRENT: ToolName = ToolName::from_static(SCRIPT_TOOL_NAME);
        (name.as_str() == LEGACY_SCRIPT_TOOL_NAME
            && !self.tools.contains_key(name)
            && self.tools.contains_key(&CURRENT))
        .then_some(CURRENT)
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

    fn entries(&self) -> impl Iterator<Item = (&ToolName, &Registered)> {
        let mut sorted = self.tools.iter();
        let mut ordered = self.registration_order.as_ref().map(|names| names.iter());
        std::iter::from_fn(move || match &mut ordered {
            Some(names) => self.tools.get_key_value(names.next()?),
            None => sorted.next(),
        })
    }

    /// Every registered name, in advertised order.
    pub fn names(&self) -> impl Iterator<Item = &ToolName> {
        self.entries().map(|(name, _)| name)
    }

    /// Every registered tool, in advertised order.
    ///
    /// Unfiltered on purpose: this is the set that was registered, not the set a
    /// particular host and policy would advertise. A caller rendering progress
    /// has to recognise a label from a tool it would never offer again.
    pub fn tools(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.entries().map(|(_, registered)| &registered.tool)
    }
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("tools", &self.names().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests;
