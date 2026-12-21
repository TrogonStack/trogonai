//! Reading back what one server publishes: its resources, its resource
//! templates, and its prompts.
//!
//! Both listings follow the same shape as the tool queries. Nothing is
//! answered while discovery is still running, the catalog is brought up to
//! date before it is read, and the authority asking is checked before the
//! catalogs are touched and again once the answer has been built. A catalog
//! that came back under an authenticated identity which has since been
//! replaced is refused rather than served, because the entries in it were
//! somebody else's to see.

use std::collections::HashSet;

use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::server_runtime::access_guard::{AccessError, OperationAccessGuard};
use crate::server_runtime::catalog::{
    FeatureCatalogKind, PromptCatalogResult, PromptSummary, ResourceCatalogResult, ResourceSummary,
};
use crate::server_runtime::connect::ServerConnect;
use crate::server_runtime::connection::{ConnectionControl, operation_deadline_ms};
use crate::server_runtime::feature_catalog::{FeatureCatalogChangedError, validate_auth_witness};
use crate::server_runtime::feature_catalog_refresh::{
    FeatureLimits, FeatureRefreshError, refresh_prompt_catalog, refresh_resource_catalog,
};
use crate::server_runtime::server::McpServer;
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

/// Why a listing could not be answered.
#[derive(Debug, thiserror::Error)]
pub enum FeatureQueryError {
    /// Servers are being discovered, so no catalog is complete enough to read.
    #[error("McpDiscoveryInProgress")]
    DiscoveryInProgress,
    /// The server publishes no resources.
    #[error("McpResourcesUnsupported")]
    ResourcesUnsupported,
    /// The server publishes no prompts.
    #[error("McpPromptsUnsupported")]
    PromptsUnsupported,
    /// The resource catalog is not one this caller may be served.
    #[error("McpResourceCatalogUnavailable")]
    ResourceCatalogUnavailable,
    /// The prompt catalog is not one this caller may be served.
    #[error("McpPromptCatalogUnavailable")]
    PromptCatalogUnavailable,
    /// The authority the listing was admitted under no longer reaches the
    /// server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The catalog could not be brought up to date.
    #[error(transparent)]
    Catalog(#[from] FeatureRefreshError),
    /// The server was authenticated as somebody else while the listing was
    /// being built.
    #[error(transparent)]
    Changed(#[from] FeatureCatalogChangedError),
}

/// Which of a server's two resource catalogs a listing is asking for.
///
/// The two are separate listings, so they are named separately here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceListing {
    /// The resources the server says exist.
    Concrete,
    /// The URI templates the server says it can fill in.
    Templates,
}

/// Everything a listing reaches that is neither the server nor the question.
#[derive(Clone, Copy)]
pub struct FeatureQuery<'call, 'reader> {
    /// How the server is reached, and under whose authority.
    pub connect: ServerConnect<'call>,
    /// Whether the subscription's reader is still going.
    pub reader: &'reader dyn ReaderStatus,
    /// How much of a catalog listing this client will read.
    pub catalog_limits: FeatureLimits<'call>,
    /// Whether servers are being discovered right now.
    pub discovering: bool,
}

impl std::fmt::Debug for FeatureQuery<'_, '_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeatureQuery")
            .field("connect", &self.connect)
            .field("discovering", &self.discovering)
            .finish_non_exhaustive()
    }
}

/// What every listing settles before it reads anything.
struct Admitted<'call> {
    /// The guard the listing is checked against, before and after.
    authority: OperationAccessGuard<'call>,
    /// What the authority is being checked against.
    target: Target<'call>,
    /// How the catalog refresh reaches the server.
    connect: ServerConnect<'call>,
}

/// Checks who is asking and works out how long the listing has.
async fn admit<'call>(
    server: &McpServer,
    name: &'call str,
    query: FeatureQuery<'call, '_>,
) -> Result<Admitted<'call>, FeatureQueryError> {
    if query.discovering {
        return Err(FeatureQueryError::DiscoveryInProgress);
    }
    let target = Target::FeatureServer(name);
    let authority =
        OperationAccessGuard::new(query.connect.access.access, query.connect.access.runtime_generation).await?;
    authority.authorize(target)?;
    let deadline_ms = operation_deadline_ms(server, query.connect.seams.clock);
    Ok(Admitted {
        authority,
        target,
        connect: ServerConnect {
            control: ConnectionControl {
                deadline_ms: Some(deadline_ms),
                ..query.connect.control
            },
            access: AuthEffectAccess {
                target,
                ..query.connect.access
            },
            ..query.connect
        },
    })
}

/// Lists what `server` publishes under `listing`.
///
/// # Errors
///
/// [`FeatureQueryError`] for a server that publishes no resources, a catalog
/// that could not be read or may not be served, or an authority that has been
/// withdrawn while the answer was being built.
pub async fn list_resources<'reader>(
    server: &mut McpServer,
    listing: ResourceListing,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    query: FeatureQuery<'_, 'reader>,
) -> Result<ResourceCatalogResult, FeatureQueryError> {
    let name = server.config.name.clone();
    let mut admitted = admit(server, name.as_str(), query).await?;
    if !server.connection.capabilities.resources {
        return Err(FeatureQueryError::ResourcesUnsupported);
    }

    if !refresh_resource_catalog(
        server,
        false,
        held,
        claimed,
        admitted.connect,
        query.reader,
        query.catalog_limits,
    )
    .await?
    {
        return Err(FeatureQueryError::ResourceCatalogUnavailable);
    }
    if listing == ResourceListing::Templates
        && !refresh_resource_catalog(
            server,
            true,
            held,
            claimed,
            admitted.connect,
            query.reader,
            query.catalog_limits,
        )
        .await?
    {
        return Err(FeatureQueryError::ResourceCatalogUnavailable);
    }

    let result = read_resources(server, listing)?;
    admitted.authority.refresh_and_authorize(admitted.target).await?;
    Ok(result)
}

/// Copies the entries out of whichever resource catalog was asked for.
fn read_resources(server: &McpServer, listing: ResourceListing) -> Result<ResourceCatalogResult, FeatureQueryError> {
    let features = &server.connection.features;
    let generation = server.auth_generation;
    if !features.is_available(FeatureCatalogKind::Resources, generation) {
        return Err(FeatureQueryError::ResourceCatalogUnavailable);
    }
    if listing == ResourceListing::Templates
        && !features.is_available(FeatureCatalogKind::ResourceTemplates, generation)
    {
        return Err(FeatureQueryError::ResourceCatalogUnavailable);
    }
    let witness = features.auth_witness(match listing {
        ResourceListing::Concrete => FeatureCatalogKind::Resources,
        ResourceListing::Templates => FeatureCatalogKind::ResourceTemplates,
    });
    let Some(resources) = features.resources.catalog.as_ref() else {
        return Err(FeatureQueryError::ResourceCatalogUnavailable);
    };
    let items = match listing {
        ResourceListing::Concrete => resources
            .items
            .iter()
            .map(|resource| ResourceSummary::from_descriptor(&server.config.name, resource))
            .collect(),
        ResourceListing::Templates => features
            .resource_templates
            .catalog
            .as_ref()
            .map(|templates| {
                templates
                    .items
                    .iter()
                    .map(|template| ResourceSummary::from_template(&server.config.name, template))
                    .collect()
            })
            .unwrap_or_default(),
    };
    validate_auth_witness(witness, generation)?;
    Ok(ResourceCatalogResult { items })
}

/// Lists the prompts `server` publishes.
///
/// # Errors
///
/// [`FeatureQueryError`] for a server that publishes no prompts, a catalog
/// that could not be read or may not be served, or an authority that has been
/// withdrawn while the answer was being built.
pub async fn list_prompts<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    query: FeatureQuery<'_, 'reader>,
) -> Result<PromptCatalogResult, FeatureQueryError> {
    let name = server.config.name.clone();
    let mut admitted = admit(server, name.as_str(), query).await?;
    if !server.connection.capabilities.prompts {
        return Err(FeatureQueryError::PromptsUnsupported);
    }

    if !refresh_prompt_catalog(
        server,
        held,
        claimed,
        admitted.connect,
        query.reader,
        query.catalog_limits,
    )
    .await?
    {
        return Err(FeatureQueryError::PromptCatalogUnavailable);
    }

    let result = read_prompts(server)?;
    admitted.authority.refresh_and_authorize(admitted.target).await?;
    Ok(result)
}

/// Copies the entries out of the prompt catalog.
fn read_prompts(server: &McpServer) -> Result<PromptCatalogResult, FeatureQueryError> {
    let features = &server.connection.features;
    let generation = server.auth_generation;
    if !features.is_available(FeatureCatalogKind::Prompts, generation) {
        return Err(FeatureQueryError::PromptCatalogUnavailable);
    }
    let witness = features.auth_witness(FeatureCatalogKind::Prompts);
    let Some(catalog) = features.prompts.catalog.as_ref() else {
        return Err(FeatureQueryError::PromptCatalogUnavailable);
    };
    let items = catalog
        .prompts
        .iter()
        .map(|prompt| PromptSummary::from_prompt(&server.config.name, prompt))
        .collect();
    validate_auth_witness(witness, generation)?;
    Ok(PromptCatalogResult { items })
}

#[cfg(test)]
mod tests;
