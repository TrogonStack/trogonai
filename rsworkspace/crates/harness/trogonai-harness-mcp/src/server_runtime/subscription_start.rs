//! Opening a server's change subscription once it is connected.
//!
//! A subscription is only worth opening when there is something to be told
//! about, so what the server said it can do decides whether one is opened at
//! all. Asking for nothing is not a failure: a server that announces no changes
//! simply has no subscription, and everything downstream reads that as a
//! catalog nothing is keeping current rather than as a connection that went
//! wrong.

use trogonai_harness_host::Tracer;

use crate::contract::McpTransport;
use crate::elicitation::Wire;
use crate::protocol_negotiation::{MODERN_PROTOCOL_VERSION, Protocol as StdioProtocol};
use crate::server_runtime::catalog_store::publish_subscription;
use crate::server_runtime::handshake::legacy_wire_for_server;
use crate::server_runtime::request_ids::reserve_http_request_id;
use crate::server_runtime::server::McpServer;
use crate::stdio::RequestError;
use crate::tool_subscription::{Filters, ReaderStatus, SubscriptionState, Transport};

/// Why a subscription could not be opened.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SubscriptionError {
    /// The server is not connected over the transport it is configured for, or
    /// its child process never settled on a protocol.
    #[error("the server has no connection to subscribe over")]
    ConnectionClosed,
    /// Every subscription generation this server could hand out has been handed
    /// out.
    #[error("the server has no subscription generations left")]
    GenerationExhausted,
    /// There was no request id left to open the subscription under.
    #[error(transparent)]
    Request(#[from] RequestError),
}

/// What a caller wants a subscription to cover.
#[derive(Clone, Copy, Debug, Default)]
pub struct SubscriptionRequest<'call> {
    /// The resources whose contents the caller wants to hear about.
    ///
    /// Ignored when the server did not say it accepts subscriptions to
    /// individual resources, because asking a server for something it said it
    /// cannot do is how a subscription gets refused wholesale.
    pub resource_subscriptions: &'call [&'call str],
    /// Whether whoever is driving the runtime can take a legacy URL elicitation
    /// completion.
    ///
    /// Only the `2025-11-25` revision delivers them, so this only matters to a
    /// server that settled on it.
    pub elicitation_url_supported: bool,
}

/// What this connection would ask to be told about.
fn subscription_filters<'call>(server: &McpServer, request: SubscriptionRequest<'call>) -> Filters<'call> {
    Filters {
        tools_list_changed: server.connection.tools_list_changed,
        resources_list_changed: server.connection.capabilities.resources_list_changed,
        prompts_list_changed: server.connection.capabilities.prompts_list_changed,
        elicitation_complete: request.elicitation_url_supported
            && legacy_wire_for_server(server) == Some(Wire::LegacyMcp202511),
        resource_subscriptions: if server.connection.capabilities.resources_subscribe {
            request.resource_subscriptions
        } else {
            &[]
        },
    }
}

/// Opens a change subscription on the connection the server is holding.
///
/// Returns `Ok(None)` when there is nothing to subscribe to, which is the
/// ordinary answer for a server that announces no changes.
///
/// The generation is spent before the transport is asked for anything, so two
/// attempts on the same connection can never be handed the same one even when
/// the first of them failed.
///
/// `reader` is only read by the event-stream transport, which is the one
/// transport whose subscription ends when something other than the subscription
/// does.
///
/// # Errors
///
/// [`SubscriptionError`] when the server is not connected over the transport it
/// is configured for, or when it has no generation or request id left to open a
/// subscription with.
pub fn create_tool_subscription<'reader>(
    server: &mut McpServer,
    request: SubscriptionRequest<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<Option<SubscriptionState<'reader>>, SubscriptionError> {
    let filters = subscription_filters(server, request);
    if !filters.any() {
        return Ok(None);
    }
    let resource_subscriptions: Vec<String> = filters
        .resource_subscriptions
        .iter()
        .map(|uri| (*uri).to_owned())
        .collect();

    let subscription_generation = server.next_subscription_generation;
    server.next_subscription_generation = subscription_generation
        .checked_add(1)
        .ok_or(SubscriptionError::GenerationExhausted)?;

    let connection_generation = server.connection_generation;
    let (transport, request_id) = match server.config.transport {
        McpTransport::Stdio => match server.stdio_protocol {
            StdioProtocol::Modern => {
                let dispatcher = server
                    .connection
                    .transport
                    .stdio_mut()
                    .ok_or(SubscriptionError::ConnectionClosed)?;
                (Transport::ModernStdio, dispatcher.reserve_request_id()?)
            }
            StdioProtocol::Legacy => {
                if server.connection.transport.stdio().is_none() {
                    return Err(SubscriptionError::ConnectionClosed);
                }
                (Transport::LegacyStdio, 0)
            }
            StdioProtocol::Unselected => return Err(SubscriptionError::ConnectionClosed),
        },
        McpTransport::Http => {
            if server.connection.negotiated_protocol_version == MODERN_PROTOCOL_VERSION {
                (Transport::ModernHttp, reserve_http_request_id(server)?)
            } else {
                if server.connection.transport.legacy_http().is_none() {
                    return Err(SubscriptionError::ConnectionClosed);
                }
                (Transport::LegacyHttp, 0)
            }
        }
        McpTransport::Sse => {
            if server.connection.transport.legacy_sse().is_none() {
                return Err(SubscriptionError::ConnectionClosed);
            }
            (Transport::LegacySse(reader), 0)
        }
    };

    let mut state = SubscriptionState::new(transport, connection_generation, resource_subscriptions);
    state.set_identity(request_id, subscription_generation);
    Ok(Some(state))
}

/// Opens a change subscription and tells the server one is watching it.
///
/// A server already being watched is left alone, so starting a subscription
/// twice on the same connection is harmless rather than a second subscription.
///
/// Here it is handed back: it is driven by whoever reads the transport's frames, and lives
/// exactly as long as that reading does.
///
/// # Errors
///
/// Every error [`create_tool_subscription`] gives.
pub fn start_tool_subscription<'reader>(
    server: &mut McpServer,
    request: SubscriptionRequest<'_>,
    reader: &'reader dyn ReaderStatus,
    tracer: &Tracer,
) -> Result<Option<SubscriptionState<'reader>>, SubscriptionError> {
    if server.connection.subscription.present {
        return Ok(None);
    }
    let Some(state) = create_tool_subscription(server, request, reader)? else {
        return Ok(None);
    };
    publish_subscription(server, state.identity(), tracer);
    Ok(Some(state))
}

#[cfg(test)]
mod tests;
