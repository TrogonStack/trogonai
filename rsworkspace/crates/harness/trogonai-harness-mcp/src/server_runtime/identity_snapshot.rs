//! Pinning one catalog entry so a later call can tell whether it is still the
//! same entry.
//!
//! A resource read or a prompt get names something the catalog listed. Between
//! naming it and calling it, the catalog can be replaced, the connection can be
//! remade, or the server can stop offering the feature at all. A snapshot
//! records enough of the catalog it was taken from that any of those can be
//! noticed afterwards.

use trogonai_harness_host::Clock;

use crate::features::prompts;
use crate::features::resources;
use crate::operation_control::{OperationControl, OperationHaltedError};
use crate::stdio::elapsed_millis;

use super::catalog::{FeatureIdentityKind, FeatureIdentitySnapshot};
use super::feature_catalog::FeatureCatalogs;

/// What pinning a catalog entry could not do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FeatureIdentityError {
    /// The resource catalog is not there to be read.
    #[error("McpResourceCatalogUnavailable")]
    ResourceCatalogUnavailable,
    /// No resource and no template answers to that URI.
    #[error("McpResourceNotFound")]
    ResourceNotFound,
    /// No template is named that.
    #[error("McpResourceTemplateNotFound")]
    ResourceTemplateNotFound,
    /// Deciding which template answers to the URI would have cost more work
    /// than one catalog's worth of matching is allowed.
    #[error("McpResourceTemplateMatchLimitExceeded")]
    ResourceTemplateMatchLimitExceeded,
    /// The prompt catalog is not there to be read.
    #[error("McpPromptCatalogUnavailable")]
    PromptCatalogUnavailable,
    /// No prompt is named that.
    #[error("McpPromptNotFound")]
    PromptNotFound,
    /// The arguments do not satisfy what the prompt declares.
    #[error("McpPromptInvalidArguments")]
    PromptInvalidArguments,
    /// The operation stopped before it got an answer.
    #[error("{0}")]
    Halted(
        /// Why it stopped.
        OperationHaltedError,
    ),
}

/// Which server a snapshot is being taken against, and which of its generations
/// are current.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogIdentity<'server> {
    /// What names the server.
    pub server_name: &'server str,
    /// Which connection the catalogs were published over.
    pub connection_generation: u64,
    /// Which authenticated identity is current.
    pub auth_generation: u64,
}

fn snapshot(
    server: CatalogIdentity<'_>,
    kind: FeatureIdentityKind,
    identity: &str,
    requested_uri: Option<&str>,
    metadata: &crate::feature_cache::SnapshotMetadata,
) -> FeatureIdentitySnapshot {
    FeatureIdentitySnapshot {
        server_name: server.server_name.to_owned(),
        identity: identity.to_owned(),
        requested_uri: requested_uri.map(ToOwned::to_owned),
        kind,
        cache_key: metadata.key,
        connection_generation: metadata.connection_generation,
        catalog_generation: metadata.catalog_generation,
    }
}

impl FeatureCatalogs {
    /// Pins the resource listed under exactly this URI, when one is.
    ///
    /// Returns `Ok(None)` when the catalog is readable and simply does not list
    /// the URI, which is what lets the caller fall through to the templates.
    ///
    /// # Errors
    ///
    /// Returns [`FeatureIdentityError::ResourceCatalogUnavailable`] when there
    /// is no resource catalog to read.
    pub fn concrete_resource_identity(
        &self,
        server: CatalogIdentity<'_>,
        uri: &str,
    ) -> Result<Option<FeatureIdentitySnapshot>, FeatureIdentityError> {
        if !self.is_available(super::catalog::FeatureCatalogKind::Resources, server.auth_generation) {
            return Err(FeatureIdentityError::ResourceCatalogUnavailable);
        }
        let Some(catalog) = self.resources.catalog.as_ref() else {
            return Ok(None);
        };
        if !catalog.contains_uri(uri) {
            return Ok(None);
        }
        let metadata = self
            .resources
            .metadata
            .as_ref()
            .ok_or(FeatureIdentityError::ResourceCatalogUnavailable)?;
        Ok(Some(snapshot(
            server,
            FeatureIdentityKind::Resource,
            uri,
            None,
            metadata,
        )))
    }

    /// Pins whatever answers to this URI: the resource listed under it, or the
    /// first template that could have produced it.
    ///
    /// The templates are walked in catalog order and the first match wins, so
    /// which template answers is decided by the server's own ordering rather
    /// than by which one fits best.
    ///
    /// # Errors
    ///
    /// Returns [`FeatureIdentityError`] when neither catalog is readable, when
    /// nothing answers to the URI, when matching runs past its work budget, or
    /// when the operation was stopped part-way through the walk.
    pub fn resource_identity_with_templates(
        &self,
        server: CatalogIdentity<'_>,
        uri: &str,
        control: &OperationControl<'_>,
        clock: &dyn Clock,
    ) -> Result<FeatureIdentitySnapshot, FeatureIdentityError> {
        if let Some(found) = self.concrete_resource_identity(server, uri)? {
            return Ok(found);
        }
        if !self.is_available(
            super::catalog::FeatureCatalogKind::ResourceTemplates,
            server.auth_generation,
        ) {
            return Err(FeatureIdentityError::ResourceCatalogUnavailable);
        }
        let mut budget = resources::TemplateMatchBudget::new(resources::DEFAULT_TEMPLATE_MATCH_STEPS);
        if let Some(catalog) = self.resource_templates.catalog.as_ref() {
            for template in &catalog.items {
                control
                    .check(elapsed_millis(clock))
                    .map_err(FeatureIdentityError::Halted)?;
                match resources::match_template_with_budget(&template.uri_template, uri, &mut budget) {
                    resources::TemplateMatchResult::Matches => {
                        let metadata = self
                            .resource_templates
                            .metadata
                            .as_ref()
                            .ok_or(FeatureIdentityError::ResourceCatalogUnavailable)?;
                        return Ok(snapshot(
                            server,
                            FeatureIdentityKind::ResourceTemplate,
                            &template.uri_template,
                            Some(uri),
                            metadata,
                        ));
                    }
                    resources::TemplateMatchResult::NoMatch => continue,
                    resources::TemplateMatchResult::WorkLimitExceeded => {
                        return Err(FeatureIdentityError::ResourceTemplateMatchLimitExceeded);
                    }
                }
            }
        }
        control
            .check(elapsed_millis(clock))
            .map_err(FeatureIdentityError::Halted)?;
        Err(FeatureIdentityError::ResourceNotFound)
    }

    /// Pins the prompt named `name`, checking the arguments against what it
    /// declares when any were given.
    ///
    /// # Errors
    ///
    /// Returns [`FeatureIdentityError`] when the catalog is not readable, when
    /// no prompt is named that, or when the arguments do not satisfy it.
    pub fn prompt_identity(
        &self,
        server: CatalogIdentity<'_>,
        name: &str,
        arguments_json: Option<&str>,
    ) -> Result<FeatureIdentitySnapshot, FeatureIdentityError> {
        if !self.is_available(super::catalog::FeatureCatalogKind::Prompts, server.auth_generation) {
            return Err(FeatureIdentityError::PromptCatalogUnavailable);
        }
        let catalog = self
            .prompts
            .catalog
            .as_ref()
            .ok_or(FeatureIdentityError::PromptCatalogUnavailable)?;
        let prompt = catalog.find(name).ok_or(FeatureIdentityError::PromptNotFound)?;
        if let Some(arguments) = arguments_json {
            prompts::validate_arguments_json(prompt, arguments, &prompts::Limits::default())
                .map_err(|_| FeatureIdentityError::PromptInvalidArguments)?;
        }
        let metadata = self
            .prompts
            .metadata
            .as_ref()
            .ok_or(FeatureIdentityError::PromptCatalogUnavailable)?;
        Ok(snapshot(server, FeatureIdentityKind::Prompt, name, None, metadata))
    }

    /// Pins the template spelled exactly `uri_template`.
    ///
    /// # Errors
    ///
    /// Returns [`FeatureIdentityError`] when the template catalog is not
    /// readable or no template is spelled that.
    pub fn resource_template_identity(
        &self,
        server: CatalogIdentity<'_>,
        uri_template: &str,
    ) -> Result<FeatureIdentitySnapshot, FeatureIdentityError> {
        if !self.is_available(
            super::catalog::FeatureCatalogKind::ResourceTemplates,
            server.auth_generation,
        ) {
            return Err(FeatureIdentityError::ResourceCatalogUnavailable);
        }
        let catalog = self
            .resource_templates
            .catalog
            .as_ref()
            .ok_or(FeatureIdentityError::ResourceCatalogUnavailable)?;
        for template in &catalog.items {
            if template.uri_template != uri_template {
                continue;
            }
            let metadata = self
                .resource_templates
                .metadata
                .as_ref()
                .ok_or(FeatureIdentityError::ResourceCatalogUnavailable)?;
            return Ok(snapshot(
                server,
                FeatureIdentityKind::ResourceTemplate,
                uri_template,
                None,
                metadata,
            ));
        }
        Err(FeatureIdentityError::ResourceTemplateNotFound)
    }

    /// Whether the entry a snapshot pinned is still the entry the catalogs
    /// publish.
    ///
    /// A snapshot taken against another server, another connection, another
    /// catalog generation or another cache partition is stale whatever the
    /// catalogs now say. Past that, the entry itself has to still be listed.
    #[must_use]
    pub fn snapshot_is_current(&self, server: CatalogIdentity<'_>, snapshot: &FeatureIdentitySnapshot) -> bool {
        if server.server_name != snapshot.server_name || server.connection_generation != snapshot.connection_generation
        {
            return false;
        }
        let kind = snapshot.kind.catalog_kind();
        if !self.is_available(kind, server.auth_generation) {
            return false;
        }
        let published = match kind {
            super::catalog::FeatureCatalogKind::Resources => self.resources.metadata.as_ref(),
            super::catalog::FeatureCatalogKind::ResourceTemplates => self.resource_templates.metadata.as_ref(),
            super::catalog::FeatureCatalogKind::Prompts => self.prompts.metadata.as_ref(),
        };
        let Some(metadata) = published else {
            return false;
        };
        if metadata.catalog_generation != snapshot.catalog_generation || metadata.key != snapshot.cache_key {
            return false;
        }
        match snapshot.kind {
            FeatureIdentityKind::Resource => self
                .resources
                .catalog
                .as_ref()
                .is_some_and(|catalog| catalog.contains_uri(&snapshot.identity)),
            FeatureIdentityKind::ResourceTemplate => {
                let Some(catalog) = self.resource_templates.catalog.as_ref() else {
                    return false;
                };
                catalog
                    .items
                    .iter()
                    .find(|template| template.uri_template == snapshot.identity)
                    .is_some_and(|template| match snapshot.requested_uri.as_deref() {
                        Some(uri) => resources::template_may_resolve(&template.uri_template, uri),
                        None => true,
                    })
            }
            FeatureIdentityKind::Prompt => self
                .prompts
                .catalog
                .as_ref()
                .is_some_and(|catalog| catalog.find(&snapshot.identity).is_some()),
        }
    }
}

#[cfg(test)]
mod tests;
