//! Reading a freshly connected child process's tool catalog and publishing it.
//!
//! This is the last step of opening a connection to a server started as a child
//! process: the whole catalog is read a page at a time, renamed and put onto the
//! server, a change subscription is opened if there is anything to subscribe to,
//! and only then is the server ready to be called.
//!
//! A page that could not be read fails the server, because a server whose
//! catalog is unknown is a server nothing can be called on, and what it records
//! is the message the failure carries. Giving up and
//! running out of time are reported as themselves: neither says the server is
//! broken, only that runtime stopped asking.
//!
//! Nothing here is written to the server until every page has arrived. A
//! catalog is published whole or not at all, so a listing that broke halfway
//! leaves the server holding what it held before rather than half a catalog.

use std::collections::HashSet;
use std::time::Duration;

use crate::features::tools;
use crate::server_runtime::catalog_store::{StoreError, feature_protocol, store_protocol_tools};
use crate::server_runtime::connection::ConnectionControl;
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::published_tools::ToolPublication;
use crate::server_runtime::requests::build_tools_list_request;
use crate::server_runtime::server::McpServer;
use crate::server_runtime::subscription_start::{SubscriptionError, SubscriptionRequest, start_tool_subscription};
use crate::stdio::{Deadline, RequestError, elapsed_millis_since_start};
use crate::stdio_dispatcher::{DispatcherSeams, RequestControl, RequestOptions};
use crate::tool_subscription::{ReaderStatus, SubscriptionState};

/// Why a server's catalog could not be discovered.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    /// Whoever asked for the connection gave up on it.
    #[error("discovering the server's tools was cancelled")]
    Cancelled,
    /// The connection attempt ran out of the time it was given.
    #[error("discovering the server's tools ran out of time")]
    TimedOut,
    /// The server did not answer with a catalog the runtime could read.
    #[error("the server's tools could not be discovered")]
    Failed,
    /// A page arrived but was not a readable `tools/list` answer.
    #[error(transparent)]
    Page(#[from] tools::Error),
    /// The catalog could not be put onto the server.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The catalog was published but no subscription could be opened over the
    /// connection that produced it.
    #[error(transparent)]
    Subscription(#[from] SubscriptionError),
}

impl DiscoveryError {
    /// What a transport failure during discovery means.
    fn from_request(error: RequestError) -> Self {
        match error {
            RequestError::Cancelled => Self::Cancelled,
            RequestError::TimedOut => Self::TimedOut,
            _ => Self::Failed,
        }
    }
}

/// Everything discovering one server's tools needs beyond the server itself.
#[derive(Clone, Copy, Debug)]
pub struct ToolDiscovery<'call> {
    /// How the tools this server publishes are named and reported.
    pub publication: &'call ToolPublication<'call>,
    /// The clock and timer the pages are read against.
    pub seams: DispatcherSeams<'call>,
    /// What bounds the whole attempt.
    pub control: ConnectionControl<'call>,
    /// The version the runtime reports itself as.
    pub app_version: &'call str,
    /// What a catalog may be made of.
    pub limits: &'call tools::Limits,
}

/// Reads the whole catalog of a connected child process and publishes it.
///
/// Returns the change subscription opened over the connection, when the server announces
/// anything worth subscribing to.
///
/// # Errors
///
/// [`DiscoveryError`] when the listing could not be read, could not be put onto
/// the server, or could not be subscribed to.
pub async fn discover_server_tools<'reader>(
    server: &mut McpServer,
    claimed: &mut HashSet<String>,
    discovery: ToolDiscovery<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, DiscoveryError> {
    let protocol = discovery.publication.protocol;
    let timeout = Duration::from_millis(server.config.startup_timeout_ms.into());
    let deadline = discovery
        .control
        .deadline_ms
        .map(|deadline_ms| Deadline::at(Duration::from_millis(deadline_ms.max(0).cast_unsigned())));

    let mut builder = tools::CatalogBuilder::new(feature_protocol(protocol));
    let mut cursor: Option<String> = None;
    loop {
        let dispatcher = server.connection.transport.stdio_mut().ok_or(DiscoveryError::Failed)?;
        let request_id = dispatcher.reserve_request_id().map_err(DiscoveryError::from_request)?;
        let request = build_tools_list_request(request_id, protocol, cursor.as_deref(), discovery.app_version);
        let response = dispatcher
            .request(
                discovery.seams,
                RequestOptions {
                    timeout,
                    send_cancellation: false,
                    control: RequestControl {
                        deadline,
                        cancel_flag: discovery.control.cancel_flag,
                        lifecycle_cancel_flag: discovery.control.lifecycle_cancel_flag,
                        ..RequestControl::default()
                    },
                    ..RequestOptions::new(request_id, &request, MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES)
                },
            )
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                server.fail(&error.to_string());
                return Err(DiscoveryError::from_request(error));
            }
        };
        let received_at_ms = elapsed_millis_since_start(discovery.seams.clock);
        let page = tools::parse_list_page(&response, feature_protocol(protocol), discovery.limits)?;
        cursor = page.next_cursor.clone();
        builder.append_page(page, received_at_ms, discovery.limits)?;
        if cursor.is_none() {
            break;
        }
    }

    let catalog = builder.finish()?;
    let auth_identity = auth_identity_for_headers(&server.connection.resolved_headers);
    store_protocol_tools(server, discovery.publication, &catalog, claimed, auth_identity)?;
    let subscription = start_tool_subscription(
        server,
        SubscriptionRequest::default(),
        reader,
        discovery.publication.tracer,
    )?;
    server.ready(elapsed_millis_since_start(discovery.seams.clock));
    Ok(subscription)
}

#[cfg(test)]
mod tests;
