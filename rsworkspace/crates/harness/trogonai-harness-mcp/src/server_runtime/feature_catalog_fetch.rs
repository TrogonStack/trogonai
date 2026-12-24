//! Reading a server's resource, template and prompt listings, page by page.
//!
//! The three listings paginate the same way a tool listing does and are held to
//! the same rule: every page of one catalog has to have come back under the same
//! authenticated identity, because a catalog stitched from two identities is a
//! catalog nobody actually has. A page that disagrees abandons the listing, and
//! the listing simply starts again, because the credential changing mid-listing
//! is what renewing it looks like from here.

use crate::auth_effects::AuthEffectAccess;
use crate::contract::TransportPrecommit;
use crate::credentials::MAX_SCOPE_REAUTHORIZATIONS;
use crate::feature_cache::Digest;
use crate::features::common::Protocol as FeatureProtocol;
use crate::features::{prompts, resources};
use crate::operation_control::OperationControl;
use crate::server_runtime::access_guard::{AccessError, ServerAccessPrecommit, reauthorize_operation};
use crate::server_runtime::catalog::FeatureCatalogKind;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::feature_catalog::{
    FetchedFeatureCatalog, FetchedPrompts, FetchedResourceTemplates, FetchedResources,
};
use crate::server_runtime::feature_request::{
    AuthIdentityChangedDuringPaginationError, ServerProtocolIdentity, accept_page_identity,
};
use crate::server_runtime::feature_send::{FeatureRequest, FeatureRequestError, send_feature_request};
use crate::server_runtime::request_ids::next_feature_request_id;
use crate::server_runtime::requests::modern_request_metadata;
use crate::server_runtime::server::McpServer;
use crate::stdio::RequestError;
use crate::streamable_http::{PostSeams, now_ms};

use trogonai_harness_host::Environment;

use crate::elicitation::Capabilities;

/// Why a feature catalog did not come back.
#[derive(Debug, thiserror::Error)]
pub enum FeatureCatalogError {
    /// One page's request did not get an answer.
    #[error(transparent)]
    Send(#[from] FeatureRequestError),
    /// The authority the listing was started under no longer reaches the
    /// server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// There were no request ids left to send a page under.
    #[error(transparent)]
    Request(#[from] RequestError),
    /// A page was not the listing it should have been, or did not agree with
    /// the pages before it.
    #[error(transparent)]
    Resources(#[from] resources::Error),
    /// A page was not a prompt listing, or did not agree with the ones before
    /// it.
    #[error(transparent)]
    Prompts(#[from] prompts::Error),
    /// The credential changed between two pages of one listing.
    #[error(transparent)]
    AuthIdentityChanged(#[from] AuthIdentityChangedDuringPaginationError),
    /// The credential kept changing, so the listing never settled.
    #[error("the credential kept changing while the catalog was being paged")]
    AuthenticationRetryLimit,
}

/// Everything a feature listing needs that is not the server itself.
#[derive(Clone, Copy)]
pub struct FeatureCatalogFetch<'call> {
    /// Sends each page's request and watches the clock while it is in flight.
    pub seams: PostSeams<'call>,
    /// When the whole listing runs out of time, and who may give up on it.
    pub control: OperationControl<'call>,
    /// What renews the credential when the server asks for one.
    pub lifecycle: &'call CredentialLifecycle<'call>,
    /// The authority the listing is being read under.
    pub access: AuthEffectAccess<'call>,
    /// Where the unattended-authorization switch is read from.
    pub environment: &'call dyn Environment,
    /// The version the runtime names itself by in each request.
    pub app_version: &'call str,
    /// How much of a resource or template listing this client will read.
    pub resource_limits: &'call resources::Limits,
    /// How much of a prompt listing this client will read.
    pub prompt_limits: &'call prompts::Limits,
}

impl std::fmt::Debug for FeatureCatalogFetch<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeatureCatalogFetch")
            .field("control", &self.control)
            .field("access", &self.access)
            .field("app_version", &self.app_version)
            .finish_non_exhaustive()
    }
}

/// Whichever of the three listings `kind` names.
///
/// # Errors
///
/// Whatever reading that listing failed with.
pub async fn fetch_feature_catalog(
    server: &mut McpServer,
    kind: FeatureCatalogKind,
    fetch: FeatureCatalogFetch<'_>,
) -> Result<FetchedFeatureCatalog, FeatureCatalogError> {
    Ok(match kind {
        FeatureCatalogKind::Resources => FetchedFeatureCatalog::Resources(fetch_resources(server, fetch).await?),
        FeatureCatalogKind::ResourceTemplates => {
            FetchedFeatureCatalog::ResourceTemplates(fetch_resource_templates(server, fetch).await?)
        }
        FeatureCatalogKind::Prompts => FetchedFeatureCatalog::Prompts(fetch_prompts(server, fetch).await?),
    })
}

/// The listing, started again whenever the credential changes under it.
///
/// # Errors
///
/// Returns [`FeatureCatalogError::AuthenticationRetryLimit`] when the credential
/// keeps changing mid-listing, and otherwise whatever one attempt failed with.
pub async fn fetch_feature_catalog_with_auth_retry(
    server: &mut McpServer,
    kind: FeatureCatalogKind,
    fetch: FeatureCatalogFetch<'_>,
) -> Result<FetchedFeatureCatalog, FeatureCatalogError> {
    let mut identity_restarts = 0_u8;
    loop {
        match fetch_feature_catalog(server, kind, fetch).await {
            Err(FeatureCatalogError::AuthIdentityChanged(_)) => {
                if identity_restarts >= MAX_SCOPE_REAUTHORIZATIONS {
                    return Err(FeatureCatalogError::AuthenticationRetryLimit);
                }
                identity_restarts = identity_restarts.saturating_add(1);
            }
            other => return other,
        }
    }
}

/// The revision this server's feature calls are spelled in.
fn protocol_of(server: &McpServer) -> FeatureProtocol {
    ServerProtocolIdentity {
        name: server.config.name.as_str(),
        negotiated_protocol_version: server.connection.negotiated_protocol_version.as_str(),
        stdio_protocol: server.stdio_protocol,
    }
    .feature_protocol()
}

/// One page's answer, and what it says about who produced it.
struct Page {
    /// The response frame.
    body: String,
    /// When it arrived.
    received_at_ms: u64,
}

/// Asks for one page and reads back what came.
///
/// Every page re-checks the authority before it is asked for, because a listing
/// long enough to paginate is long enough for the authority to be taken away
/// halfway through.
async fn fetch_page(
    server: &mut McpServer,
    fetch: FeatureCatalogFetch<'_>,
    producing_identity: &mut Option<Digest>,
    render: impl FnOnce(u64, &str) -> String,
) -> Result<Page, FeatureCatalogError> {
    reauthorize_operation(
        fetch.access.access,
        fetch.access.runtime_generation,
        fetch.access.target,
    )
    .await?;
    let request_id = next_feature_request_id(server)?;
    let metadata = modern_request_metadata(fetch.app_version, None, Capabilities::default());
    let body = render(request_id, &metadata);
    let guard = ServerAccessPrecommit::new(
        fetch.access.access,
        fetch.access.runtime_generation,
        fetch.access.target,
        None,
    );
    let mut precommit = TransportPrecommit::new(&guard);
    let mut answer = send_feature_request(
        server,
        FeatureRequest {
            request_id,
            body: &body,
            seams: fetch.seams,
            control: fetch.control,
            lifecycle: fetch.lifecycle,
            access: fetch.access,
            environment: fetch.environment,
            elicitation: None,
            host: None,
        },
        Some(&mut precommit),
    )
    .await?;
    let received_at_ms = now_ms(fetch.seams.clock).max(0).cast_unsigned();
    accept_page_identity(producing_identity, answer.auth_identity)?;
    Ok(Page {
        body: std::mem::take(&mut answer.body),
        received_at_ms,
    })
}

/// Every resource the server lists.
///
/// # Errors
///
/// Whatever asking for or reading a page failed with.
pub async fn fetch_resources(
    server: &mut McpServer,
    fetch: FeatureCatalogFetch<'_>,
) -> Result<FetchedResources, FeatureCatalogError> {
    let mut builder = resources::ResourceCatalogBuilder::new(protocol_of(server));
    let mut cursor: Option<String> = None;
    let mut producing_identity: Option<Digest> = None;
    loop {
        let protocol = protocol_of(server);
        let carried = cursor.clone();
        let page = fetch_page(server, fetch, &mut producing_identity, |request_id, metadata| {
            resources::build_list_request(request_id, protocol, carried.as_deref(), metadata)
        })
        .await?;
        let parsed = resources::parse_resource_page(&page.body, protocol, fetch.resource_limits)?;
        cursor.clone_from(&parsed.next_cursor);
        builder.append_page(parsed, page.received_at_ms, fetch.resource_limits)?;
        if cursor.is_none() {
            return Ok(FetchedResources {
                catalog: builder.finish()?,
                auth_identity: producing_identity,
            });
        }
    }
}

/// Every resource template the server lists.
///
/// # Errors
///
/// Whatever asking for or reading a page failed with.
pub async fn fetch_resource_templates(
    server: &mut McpServer,
    fetch: FeatureCatalogFetch<'_>,
) -> Result<FetchedResourceTemplates, FeatureCatalogError> {
    let mut builder = resources::TemplateCatalogBuilder::new(protocol_of(server));
    let mut cursor: Option<String> = None;
    let mut producing_identity: Option<Digest> = None;
    loop {
        let protocol = protocol_of(server);
        let carried = cursor.clone();
        let page = fetch_page(server, fetch, &mut producing_identity, |request_id, metadata| {
            resources::build_templates_list_request(request_id, protocol, carried.as_deref(), metadata)
        })
        .await?;
        let parsed = resources::parse_template_page(&page.body, protocol, fetch.resource_limits)?;
        cursor.clone_from(&parsed.next_cursor);
        builder.append_page(parsed, page.received_at_ms, fetch.resource_limits)?;
        if cursor.is_none() {
            return Ok(FetchedResourceTemplates {
                catalog: builder.finish()?,
                auth_identity: producing_identity,
            });
        }
    }
}

/// Every prompt the server lists.
///
/// # Errors
///
/// Whatever asking for or reading a page failed with.
pub async fn fetch_prompts(
    server: &mut McpServer,
    fetch: FeatureCatalogFetch<'_>,
) -> Result<FetchedPrompts, FeatureCatalogError> {
    let mut builder = prompts::CatalogBuilder::new(protocol_of(server));
    let mut cursor: Option<String> = None;
    let mut producing_identity: Option<Digest> = None;
    loop {
        let protocol = protocol_of(server);
        let carried = cursor.clone();
        let page = fetch_page(server, fetch, &mut producing_identity, |request_id, metadata| {
            prompts::build_list_request(request_id, protocol, carried.as_deref(), metadata)
        })
        .await?;
        let parsed = prompts::parse_list_page(&page.body, protocol, fetch.prompt_limits)?;
        cursor.clone_from(&parsed.next_cursor);
        builder.append_page(parsed, page.received_at_ms, fetch.prompt_limits)?;
        if cursor.is_none() {
            return Ok(FetchedPrompts {
                catalog: builder.finish()?,
                auth_identity: producing_identity,
            });
        }
    }
}

#[cfg(test)]
mod tests;
