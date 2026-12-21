//! Making sure a server is telling us when a resource we have read changes.
//!
//! A read is only worth caching for as long as somebody would notice it going
//! stale, and the only thing that notices is a subscription that covers the
//! resource. So the first read of a resource widens the subscription to include
//! it, and every resource already in the cache is carried into the replacement
//! so that widening the watch for one read does not stop the watch on the rest.
//!
//! A subscription cannot be widened in place: it is opened once with the set of
//! resources it covers. Replacing it means everything learned under the old one
//! stops being vouched for, so every cached snapshot is expired at the handover
//! rather than carried across it.

use trogonai_harness_host::{Tracer, trace_log};

use crate::auth_effects::AuthEffectAccess;
use crate::features::common::Protocol as FeatureProtocol;
use crate::runtime::Access;

use super::access_guard::{AccessError, OperationAccessGuard};
use super::catalog_refresh::WatchedServer;
use super::feature_request::ServerProtocolIdentity;
use super::resource_read_cache::{append_unique_uri, expire_snapshots_for_subscription_handoff};
use super::subscription_start::{SubscriptionError, SubscriptionRequest, start_tool_subscription};
use crate::tool_subscription::ReaderStatus;

mod constants;
use constants::TRACE_SCOPE;

/// Why the watch on a resource could not be settled.
#[derive(Debug, thiserror::Error)]
pub enum ResourceWatchError {
    /// The caller's authority no longer reaches the server.
    #[error("{0}")]
    Access(#[from] AccessError),
    /// The replacement subscription could not be opened.
    #[error("{0}")]
    Subscription(#[from] SubscriptionError),
}

/// What became of a request to watch a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceWatch {
    /// A subscription covering the resource is now in place.
    Watching,
    /// The subscription already covered the resource.
    AlreadyWatched,
    /// The server did not say it accepts subscriptions to individual
    /// resources, or does not speak the revision that delivers the updates.
    Unsupported,
    /// Only a caller with the runtime's whole authority may change what a
    /// server is watched for, and this one has less than that.
    NotThisCallers,
    /// The replacement subscription found nothing worth subscribing to, so the
    /// server is now watched for nothing at all.
    NothingToWatch,
}

/// Widens `watched`'s subscription to cover `requested_uri`.
///
/// The replacement covers every resource the read cache is holding as well as
/// the requested one, so a subscription is never narrowed by being widened.
///
/// # Errors
///
/// Returns [`ResourceWatchError`] when the caller's authority no longer reaches
/// the server, or when the replacement subscription could not be opened.
pub async fn ensure_resource_update_subscription<'reader>(
    watched: &mut WatchedServer<'reader>,
    requested_uri: &str,
    access: AuthEffectAccess<'_>,
    reader: &'reader dyn ReaderStatus,
    elicitation_url_supported: bool,
    tracer: &Tracer,
) -> Result<ResourceWatch, ResourceWatchError> {
    let guard = OperationAccessGuard::new(access.access, access.runtime_generation).await?;
    guard.authorize(access.target)?;
    if !matches!(access.access, Access::Unrestricted) {
        return Ok(ResourceWatch::NotThisCallers);
    }
    let server = &mut watched.server;
    let identity = ServerProtocolIdentity {
        name: server.config.name.as_str(),
        negotiated_protocol_version: &server.connection.negotiated_protocol_version,
        stdio_protocol: server.stdio_protocol,
    };
    if !server.connection.capabilities.resources_subscribe || identity.feature_protocol() != FeatureProtocol::Modern {
        return Ok(ResourceWatch::Unsupported);
    }

    if let Some(subscription) = watched.subscription.as_ref()
        && subscription.subscribes_to_resource(requested_uri)
    {
        return Ok(ResourceWatch::AlreadyWatched);
    }

    let mut uris: Vec<String> = Vec::new();
    for entry in server.connection.resource_read_cache.entries() {
        append_unique_uri(&mut uris, &entry.uri);
    }
    append_unique_uri(&mut uris, requested_uri);
    if let Some(subscription) = watched.subscription.as_ref() {
        for uri in subscription.resource_subscriptions() {
            append_unique_uri(&mut uris, uri);
        }
    }

    drop(watched.subscription.take());
    server.stop_subscription();
    expire_snapshots_for_subscription_handoff(
        &mut server.connection.tool_catalog,
        &mut server.connection.features,
        &mut server.connection.resource_read_cache,
    );

    let borrowed: Vec<&str> = uris.iter().map(String::as_str).collect();
    let started = start_tool_subscription(
        server,
        SubscriptionRequest {
            resource_subscriptions: &borrowed,
            elicitation_url_supported,
        },
        reader,
        tracer,
    )
    .inspect_err(|error| {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "resource update subscription unavailable server={} uri={} err={}",
            server.config.name,
            requested_uri,
            error
        );
    })?;

    let Some(state) = started else {
        return Ok(ResourceWatch::NothingToWatch);
    };
    watched.subscription = Some(state);
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "resource update subscription installed server={} watched_resources={}",
        server.config.name,
        uris.len()
    );
    Ok(ResourceWatch::Watching)
}

#[cfg(test)]
mod tests;
