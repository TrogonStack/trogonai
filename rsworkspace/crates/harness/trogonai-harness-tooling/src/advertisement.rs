//! What the model is told it can call.
//!
//! `tool_projection.buildToolProjection` builds three values: every selected
//! name, the locally dispatched function schemas, and a guidance blob for tools
//! with custom provider advertisements.
//!
//! Here the projection is [`Advertisement`], a list of [`ToolSpec`] and the
//! guidance that goes with it. Serialization happens once, at the provider, so
//! nothing in this crate parses a string it wrote itself.

use std::collections::BTreeSet;

use trogonai_harness_contracts::{PermissionMode, Tool, ToolAdvertisement, ToolSpec};
use trogonai_harness_host::Host;
use trogonai_harness_types::ToolName;

use crate::registry::Registry;

mod constants;
pub use constants::GUIDANCE_SEPARATOR;

/// Which tools a projection may draw from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AdvertisedScope {
    /// Every registered tool, and anything found later.
    #[default]
    Everything,
    /// Only the tools named here.
    OnlyNamed(BTreeSet<ToolName>),
}

impl AdvertisedScope {
    /// Restricts a projection to a named set.
    pub fn only(names: impl IntoIterator<Item = ToolName>) -> Self {
        Self::OnlyNamed(names.into_iter().collect())
    }

    /// Whether a tool of this name may be offered.
    #[must_use]
    pub fn admits(&self, name: &ToolName) -> bool {
        match self {
            Self::Everything => true,
            Self::OnlyNamed(names) => names.contains(name),
        }
    }
}

/// The tools offered for one turn, and the prose that goes with them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Advertisement {
    /// Every selected registry name, including tools executed by the provider.
    pub advertised_names: Vec<ToolName>,
    /// Schemas sent to the provider, in advertised order.
    ///
    /// Provider-executed tools and tools with custom provider advertisements do
    /// not appear here. Their names remain in [`Self::advertised_names`] so
    /// admission can still distinguish an advertised call from an invented one.
    pub tools: Vec<ToolSpec>,
    /// Prose contributed by the tools that describe themselves, joined by
    /// [`GUIDANCE_SEPARATOR`]. Empty when no advertised tool contributed any.
    pub guidance: String,
    /// Every spec a step of this turn may show the model, in registry order.
    /// Read through [`Self::offered_specs`].
    offered: Vec<ToolSpec>,
    /// What this projection was built under, so a later addition is held to the
    /// same restriction. Private: it is a constraint, not a result.
    scope: AdvertisedScope,
}

impl Advertisement {
    /// Every advertised name, in advertised order.
    pub fn names(&self) -> impl Iterator<Item = &ToolName> {
        self.advertised_names.iter()
    }

    /// Whether a name is already offered this turn.
    #[must_use]
    pub fn advertises(&self, name: &ToolName) -> bool {
        self.advertised_names.iter().any(|candidate| candidate == name)
    }

    /// Every spec a step of this turn may show the model, in registry order.
    ///
    /// This is what a provider request carries; each step then decides what to
    /// put in front of the model. Scope, host and permission policy are hard
    /// limits here: a request never offers a tool one of them refused, since
    /// admission would refuse its call.
    ///
    /// Unlike [`Self::tools`] it keeps the tools the provider runs and the tools
    /// that describe themselves in guidance, because a provider still needs
    /// their declarations to offer them its own way. It also keeps a tool that
    /// is not advertised ([`Tool::is_advertised`]): that keeps it out of the
    /// standing names and guidance, not out of a step that needs it, as `vision`
    /// is needed when an image has to be described for a model that cannot see.
    /// Dynamic tools added by [`Self::extended_with`] travel separately and are
    /// not here.
    #[must_use]
    pub fn offered_specs(&self) -> &[ToolSpec] {
        &self.offered
    }

    /// Appends tools discovered at runtime, keeping the first claim on a name.
    ///
    /// This is `buildGatewayToolsJsonWithSelectedDynamicSchemas`, which exists so
    /// a server-supplied tool can be offered alongside the built-in ones without
    /// shadowing one. A name already advertised wins, because the built-in
    /// behind it is the one dispatch would actually run.
    ///
    /// A restricted projection admits nothing it was not already told to admit.
    #[must_use]
    pub fn extended_with(mut self, dynamic: impl IntoIterator<Item = ToolSpec>) -> Self {
        let mut taken: BTreeSet<ToolName> = self.names().cloned().collect();
        for spec in dynamic {
            if self.scope.admits(&spec.name) && taken.insert(spec.name.clone()) {
                self.advertised_names.push(spec.name.clone());
                self.tools.push(spec);
            }
        }
        self
    }

    /// What this projection was built under.
    #[must_use]
    pub fn scope(&self) -> &AdvertisedScope {
        &self.scope
    }
}

impl Registry {
    /// Specs to advertise to the model.
    ///
    /// [`Registry::advertise`] without the guidance, for a caller that only
    /// needs the schemas. The filtering is described there.
    #[must_use]
    pub fn advertised(&self, host: &Host, policy: &dyn ToolAdvertisement, mode: PermissionMode) -> Vec<ToolSpec> {
        self.advertise(host, policy, mode).tools
    }

    /// The tools this host and policy will offer the model, with their guidance.
    ///
    /// [`Registry::advertise_within`] over every registered tool.
    #[must_use]
    pub fn advertise(&self, host: &Host, policy: &dyn ToolAdvertisement, mode: PermissionMode) -> Advertisement {
        self.advertise_within(AdvertisedScope::Everything, host, policy, mode)
    }

    /// The tools offered the model, drawn only from `scope`.
    ///
    /// Three hard filters, in the order `writeBuiltinTool` applies them: the
    /// scope drops what this role may not use at all, the host drops what this
    /// environment cannot run, and the policy drops what the user's rules
    /// refuse. What survives them is [`Advertisement::offered_specs`]. The order
    /// is not arbitrary. Scope first means a role's own limits are not
    /// something a host capability or a permission rule can talk it out of.
    ///
    /// A fourth filter then shapes the standing advertisement only: a tool
    /// that is dispatchable but not for the model to call unprompted
    /// ([`Tool::is_advertised`]) gets no name and no guidance, though a step
    /// may still offer it.
    #[must_use]
    pub fn advertise_within(
        &self,
        scope: AdvertisedScope,
        host: &Host,
        policy: &dyn ToolAdvertisement,
        mode: PermissionMode,
    ) -> Advertisement {
        let admitted = self
            .tools()
            .filter(|tool| scope.admits(&tool.spec().name))
            .filter(|tool| tool.is_available(host))
            .filter(|tool| Self::policy_admits(policy, tool.as_ref(), mode));

        let mut offered = Vec::new();
        let mut tools = Vec::new();
        let mut advertised_names = Vec::new();
        let mut guidance = String::new();
        for tool in admitted {
            offered.push(tool.spec().clone());
            if !tool.is_advertised() {
                continue;
            }
            let prose = tool.guidance();
            advertised_names.push(tool.spec().name.clone());
            if let Some(prose) = prose {
                if !guidance.is_empty() {
                    guidance.push_str(GUIDANCE_SEPARATOR);
                }
                guidance.push_str(prose);
            }
            if !tool.is_provider_executed() && prose.is_none() {
                tools.push(tool.spec().clone());
            }
        }
        Advertisement {
            advertised_names,
            tools,
            guidance,
            offered,
            scope,
        }
    }

    fn policy_admits(policy: &dyn ToolAdvertisement, tool: &dyn Tool, mode: PermissionMode) -> bool {
        if tool.is_provider_executed() {
            policy.advertises_provider_executed(tool.spec(), mode)
        } else {
            policy.advertises(tool.spec(), mode)
        }
    }
}

#[cfg(test)]
mod tests;
