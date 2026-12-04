//! Putting a server back under a live change subscription after its last one
//! ended.
//!
//! A subscription ends for one of a handful of reasons, and each of them says
//! something different about the connection underneath it. A server that said
//! it cannot subscribe, and a subscription somebody deliberately stopped, are
//! both settled: there is nothing to put back. The rest are recoverable, and
//! what recovering means depends on why the old one ended.
//!
//! A refusal means the connection is presenting credentials the server will not
//! take. What the refusal said is written down first, so a person can act on it,
//! and only an endpoint the runtime is allowed to answer without a person gets a new
//! connection straight away.
//!
//! An expired session means the connection itself is gone even though the
//! credentials are fine, so a fresh one is opened speaking the same revision.
//!
//! A stream that simply closed is the ordinary case: renew the credentials, and
//! open the connection again only when the older transports need it, because
//! those settle their headers once. Anything else just subscribes again over the
//! connection it already has.

use std::collections::HashSet;

use crate::server_runtime::auth_challenge_capture::{AuthorityChangedError, capture_auth_header};
use crate::server_runtime::connect::ServerConnect;
use crate::server_runtime::credential_lifecycle::{
    CredentialError, authorize_pending_challenge_if_automated, refresh_shared_credentials,
};
use crate::server_runtime::legacy_reconnect::{
    Reconnect, ReconnectError, reconnect_legacy, recover_legacy_http_session,
};
use crate::server_runtime::server::{McpServer, ServerTransport};
use crate::server_runtime::subscription_start::{SubscriptionError, SubscriptionRequest, start_tool_subscription};
use crate::stdio::elapsed_millis;
use crate::tool_subscription::{FinishReason, ReaderStatus, SubscriptionState};

mod constants;
use constants::TRACE_SCOPE;

/// Why a finished subscription could not be replaced.
#[derive(Debug, thiserror::Error)]
pub enum RecoveryError {
    /// The refusal could not be written down, because the credentials it was
    /// made under are being given up.
    #[error(transparent)]
    Authority(#[from] AuthorityChangedError),
    /// The credentials could not be renewed.
    #[error(transparent)]
    Credentials(#[from] CredentialError),
    /// A replacement connection could not be opened.
    #[error(transparent)]
    Reconnect(#[from] Box<ReconnectError>),
    /// A replacement subscription could not be opened over the connection that
    /// is already there.
    #[error(transparent)]
    Subscription(#[from] SubscriptionError),
}

impl From<ReconnectError> for RecoveryError {
    fn from(error: ReconnectError) -> Self {
        Self::Reconnect(Box::new(error))
    }
}

/// Whether a modern connection's refusal is left standing rather than cleared.
///
/// A refusal on one of the older transports is answered by opening the
/// connection again, so the subscription that carried it has done its job and
/// goes. A modern connection has no such follow-up, and dropping the
/// subscription would throw away the only record that the server refused, so it
/// is kept exactly where it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RetainModernRefusal {
    /// Keep it.
    #[default]
    Yes,
    /// Drop it like any other finished subscription.
    No,
}

/// Whether a server is holding one of the two older transports open.
fn holds_legacy_transport(transport: &ServerTransport) -> bool {
    matches!(
        transport,
        ServerTransport::LegacyHttp(_) | ServerTransport::LegacySse(_)
    )
}

/// Reads why `held` finished and gives it up, when it has finished at all.
///
/// Returns `None` while the subscription is still running, and also when there
/// is no subscription to read. A refusal that is being kept
/// ([`RetainModernRefusal::Yes`] on a modern connection) is reported without
/// `held` being given up: the caller is told what happened and the record stays
/// where it is.
#[must_use]
pub fn take_finished_tool_subscription<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    retain: RetainModernRefusal,
) -> Option<FinishReason> {
    let previous = held.as_mut()?;
    if !previous.is_finished() {
        return None;
    }
    let reason = previous.finish_reason();
    if retain == RetainModernRefusal::Yes
        && reason == FinishReason::AuthenticationRequired
        && !holds_legacy_transport(&server.connection.transport)
    {
        return Some(reason);
    }
    previous.request_stop();
    *held = None;
    server.stop_subscription();
    Some(reason)
}

/// Puts `server` back under a subscription after the one in `held` ended.
///
/// Does nothing while the subscription is still running, and nothing for the
/// two endings that are settled: a server that cannot subscribe, and a
/// subscription somebody stopped on purpose.
///
/// # Errors
///
/// [`RecoveryError`] when writing down a refusal, renewing the credentials,
/// opening a replacement connection, or subscribing again did not work out. The
/// finished subscription has already been given up by then, so the server is
/// left connected but unwatched rather than half-recovered.
pub async fn recover_finished_tool_subscription<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<(), RecoveryError> {
    let Some(reason) = take_finished_tool_subscription(server, held, RetainModernRefusal::Yes) else {
        return Ok(());
    };
    match reason {
        FinishReason::Running | FinishReason::Unsupported | FinishReason::Cancelled => {
            return Ok(());
        }
        FinishReason::AuthenticationRequired => {
            let challenge = match &server.connection.transport {
                ServerTransport::LegacyHttp(client) => client.copy_auth_challenge(),
                ServerTransport::LegacySse(connection) => connection.auth_challenge(),
                ServerTransport::Detached | ServerTransport::Stdio(_) => return Ok(()),
            };
            capture_auth_header(server, challenge.as_deref(), connect.waiters)?;
            if !authorize_pending_challenge_if_automated(server, connect.lifecycle, connect.environment).await? {
                return Ok(());
            }
            *held = reconnect_legacy(server, claimed, connect, Reconnect::WhenCredentialsChanged, reader).await?;
        }
        FinishReason::SessionExpired => {
            *held = recover_legacy_http_session(server, claimed, connect, reader).await?;
        }
        FinishReason::Closed => {
            let renewed = if server.config.transport == crate::contract::McpTransport::Stdio {
                false
            } else {
                refresh_shared_credentials(server, connect.lifecycle, elapsed_millis(connect.seams.clock)).await?
            };
            *held = match &server.connection.transport {
                ServerTransport::LegacySse(_) => {
                    reconnect_legacy(server, claimed, connect, Reconnect::Always, reader).await?
                }
                ServerTransport::LegacyHttp(_) if renewed => {
                    reconnect_legacy(server, claimed, connect, Reconnect::WhenCredentialsChanged, reader).await?
                }
                _ => start_tool_subscription(
                    server,
                    SubscriptionRequest::default(),
                    reader,
                    connect.publication.tracer,
                )?,
            };
        }
    }
    trogonai_harness_host::trace_log!(
        connect.publication.tracer,
        TRACE_SCOPE,
        "tool subscription restarted after listener completion server={}",
        server.config.name
    );
    Ok(())
}

/// Opens the change subscription again once a refusal has been authorized.
///
/// Only a subscription that ended because the server refused it is worth
/// resuming: every other ending has its own recovery, and a subscription that
/// is still running is left where it is.
///
/// Unlike [`recover_finished_tool_subscription`], a refusal on a modern
/// connection is given up here rather than kept, because the credentials that
/// refusal was about have just been settled.
///
/// # Errors
///
/// [`RecoveryError`] when the replacement connection or the replacement
/// subscription did not come up.
pub async fn resume_tool_subscription_after_authentication<'reader>(
    server: &mut McpServer,
    held: &mut Option<SubscriptionState<'reader>>,
    claimed: &mut HashSet<String>,
    connect: ServerConnect<'_>,
    reader: &'reader dyn ReaderStatus,
) -> Result<(), RecoveryError> {
    let Some(reason) = take_finished_tool_subscription(server, held, RetainModernRefusal::No) else {
        return Ok(());
    };
    if reason != FinishReason::AuthenticationRequired {
        return Ok(());
    }
    *held = if holds_legacy_transport(&server.connection.transport) {
        reconnect_legacy(server, claimed, connect, Reconnect::WhenCredentialsChanged, reader).await?
    } else {
        start_tool_subscription(
            server,
            SubscriptionRequest::default(),
            reader,
            connect.publication.tracer,
        )?
    };
    Ok(())
}

#[cfg(test)]
mod tests;
