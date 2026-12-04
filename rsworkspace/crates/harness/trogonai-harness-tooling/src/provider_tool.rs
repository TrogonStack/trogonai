//! Provider-executed tool descriptors, kept apart from host executor tools.
//!
//! A host tool manifest entry marked `provider_executed` names a tool the
//! model's own backend executes; the embed host never receives a callback
//! and [`crate::host_tool_runtime::HostToolRuntime::from_definitions`] still
//! rejects any such entry it is given. This module splits a mixed manifest
//! into the host-executed definitions that broker still parses and the
//! provider-executed descriptors that get registered separately, rejecting
//! unknown provider tool names and any name claimed by both groups.

use trogonai_harness_types::ToolName;

use crate::host_tool_runtime::HostToolDefinition;

/// A provider tool this runtime knows how to advertise.
///
/// Only the canonical `web_search` tool is supported today; any other name
/// marked `provider_executed` is rejected as unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderToolName {
    /// The canonical provider-executed web search tool.
    WebSearch,
}

impl ProviderToolName {
    /// The wire name a host tool manifest entry must use for this tool.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WebSearch => "web_search",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        match name {
            "web_search" => Some(Self::WebSearch),
            _ => None,
        }
    }
}

/// A host manifest entry naming a provider tool this runtime does not support.
#[derive(Debug, Clone, thiserror::Error)]
#[error("unknown provider tool: {0}")]
pub struct UnknownProviderToolError(pub String);
/// Former name of [`UnknownProviderToolError`].
pub type UnknownProviderTool = UnknownProviderToolError;

/// One provider-executed tool descriptor, split out of a host manifest.
#[derive(Debug, Clone)]
pub struct ProviderToolDescriptor {
    name: ProviderToolName,
}

impl ProviderToolDescriptor {
    /// The provider tool this descriptor names.
    pub fn name(&self) -> ProviderToolName {
        self.name
    }
}

/// A host manifest split into host-executed and provider-executed groups.
#[derive(Debug, Clone, Default)]
pub struct SplitHostDefinitions {
    /// Definitions [`crate::host_tool_runtime::HostToolRuntime::from_definitions`]
    /// still parses and registers.
    pub host: Vec<HostToolDefinition>,
    /// Provider-executed descriptors to register outside the host broker.
    pub provider: Vec<ProviderToolDescriptor>,
}

/// Why a manifest could not be split into host and provider groups.
#[derive(Debug, Clone, thiserror::Error)]
pub enum SplitError {
    /// A `provider_executed` entry named a tool this runtime does not support.
    #[error(transparent)]
    UnknownProviderTool(#[from] UnknownProviderToolError),
    /// Two `provider_executed` entries claimed the same provider tool.
    #[error("duplicate provider tool: {0}")]
    DuplicateProviderTool(String),
    /// A name was claimed by both a host-executed and a provider-executed entry.
    #[error("tool name claimed by both host and provider entries: {0}")]
    MixedHostAndProviderTool(String),
}

/// Splits a host manifest into host-executed and provider-executed groups.
///
/// Every `provider_executed` entry must name a supported [`ProviderToolName`];
/// no provider name may repeat, and no name may appear in both groups.
pub fn split_host_definitions(definitions: Vec<HostToolDefinition>) -> Result<SplitHostDefinitions, SplitError> {
    let mut split = SplitHostDefinitions::default();
    let mut provider_names: Vec<ToolName> = Vec::new();
    let mut host_names: Vec<ToolName> = Vec::new();

    for definition in definitions {
        if definition.provider_executed {
            let name = definition.spec.name.clone();
            let parsed = ProviderToolName::parse(name.as_str())
                .ok_or_else(|| UnknownProviderToolError(name.as_str().to_string()))?;
            if provider_names.iter().any(|existing| existing == &name) {
                return Err(SplitError::DuplicateProviderTool(name.as_str().to_string()));
            }
            provider_names.push(name);
            split.provider.push(ProviderToolDescriptor { name: parsed });
        } else {
            let name = definition.spec.name.clone();
            host_names.push(name);
            split.host.push(definition);
        }
    }

    for provider_name in &provider_names {
        if host_names.iter().any(|existing| existing == provider_name) {
            return Err(SplitError::MixedHostAndProviderTool(provider_name.as_str().to_string()));
        }
    }

    Ok(split)
}

#[cfg(test)]
mod tests;
