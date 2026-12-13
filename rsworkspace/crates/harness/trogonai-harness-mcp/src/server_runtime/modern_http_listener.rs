//! Carrying a subscription's listen requests out over streamable HTTP.
//!
//! A modern HTTP subscription is one long-lived request that stays open while
//! the server pushes notifications down it. Deciding what to ask for and what
//! the answer has to look like is the subscription listener's job; opening the
//! request is this one's, because the address, the session and the credentials
//! all belong to the server rather than to the subscription.
//!
//! The listen only goes out if the server is still the one the subscription was
//! opened against: the same run of the connection, still on HTTP, and still
//! speaking the revision that has a listener at all. A subscription that
//! outlived its connection asks for nothing.

use std::cell::Cell;

use async_trait::async_trait;
use trogonai_harness_host::Environment;

use crate::access_policy::Target;
use crate::auth_effects::{AuthEffectAccess, AuthRetryPolicy};
use crate::contract::{McpTransport, TransportPrecommit};
use crate::operation_control::{CancellationSources, OperationControl};
use crate::protocol_negotiation::MODERN_PROTOCOL_VERSION;
use crate::runtime::Access;
use crate::server_runtime::access_guard::ServerAccessPrecommit;
use crate::server_runtime::authenticated_post::{AuthenticatedPostError, PostAuthorization, authenticated_post};
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::limits::MCP_SUBSCRIPTION_EVENT_CAP_BYTES;
use crate::server_runtime::server::McpServer;
use crate::stdio::elapsed_millis;
use crate::streamable_http::{EventSinks, PostOptions, PostSeams, ResponseLimits, StatusAllowances};
use crate::subscription_listener::{HttpListen, HttpListener, ListenerRefusalError};

/// What a listen request would hold the right to publish.
type ListenPrecommit = TransportPrecommit<&'static ServerAccessPrecommit<'static>>;

/// A listen holds no such right: it publishes nothing a caller could take back.
const fn unguarded() -> Option<&'static mut ListenPrecommit> {
    None
}

/// Opens a subscription's listen requests on one server's HTTP connection.
pub struct ModernHttpListener<'run> {
    server: Cell<Option<&'run mut McpServer>>,
    seams: PostSeams<'run>,
    lifecycle: &'run CredentialLifecycle<'run>,
    environment: &'run dyn Environment,
}

impl std::fmt::Debug for ModernHttpListener<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ModernHttpListener").finish_non_exhaustive()
    }
}

impl<'run> ModernHttpListener<'run> {
    /// A listener that opens its requests on `server`.
    pub fn over(
        server: &'run mut McpServer,
        seams: PostSeams<'run>,
        lifecycle: &'run CredentialLifecycle<'run>,
        environment: &'run dyn Environment,
    ) -> Self {
        Self {
            server: Cell::new(Some(server)),
            seams,
            lifecycle,
            environment,
        }
    }

    /// Hands the server back once nothing is listening on it any more.
    ///
    /// `None` when a listen was dropped before it finished, since that listen
    /// still held the server and never put it back.
    #[must_use]
    pub fn into_server(self) -> Option<&'run mut McpServer> {
        self.server.into_inner()
    }
}

/// The refusal a listen gets when the connection it belongs to is not the one
/// the server is holding.
fn connection_gone() -> ListenerRefusalError {
    ListenerRefusalError::Refused {
        reason: "the connection the subscription was opened on is gone".to_owned(),
    }
}

/// The refusal a listen gets while another listen is already open on the same
/// server.
fn already_listening() -> ListenerRefusalError {
    ListenerRefusalError::Refused {
        reason: "another listen is already open on this server".to_owned(),
    }
}

/// How a request that did not get an answer ends the listen attempt.
fn refusal_for(error: &AuthenticatedPostError) -> ListenerRefusalError {
    match error {
        AuthenticatedPostError::AuthenticationRetryLimit | AuthenticatedPostError::AuthenticationUpdated => {
            ListenerRefusalError::AuthenticationRequired
        }
        other => ListenerRefusalError::Refused {
            reason: other.to_string(),
        },
    }
}

impl ModernHttpListener<'_> {
    /// Opens one listen request on a server nothing else is listening on.
    async fn listen_on(&self, server: &mut McpServer, listen: HttpListen<'_>) -> Result<String, ListenerRefusalError> {
        if server.config.name != listen.server_name
            || server.connection_generation != listen.connection_generation
            || server.config.transport != McpTransport::Http
            || server.connection.negotiated_protocol_version != MODERN_PROTOCOL_VERSION
        {
            return Err(connection_gone());
        }
        let name = server.config.name.clone();
        let url = server.config.remote_url().map_err(|_| connection_gone())?.to_owned();

        let remaining = i64::try_from(listen.deadline.remaining(self.seams.clock).as_millis()).unwrap_or(i64::MAX);
        let answer = authenticated_post(
            server,
            self.seams,
            PostOptions {
                url: &url,
                static_headers: &[],
                request_body: listen.request_body,
                input_schema_json: None,
                limits: ResponseLimits {
                    max_response_bytes: MCP_SUBSCRIPTION_EVENT_CAP_BYTES,
                    max_event_bytes: MCP_SUBSCRIPTION_EVENT_CAP_BYTES,
                },
                allowances: StatusAllowances::default(),
                sinks: EventSinks {
                    progress: None,
                    notifications: Some(listen.notifications),
                },
                long_lived: true,
                control: OperationControl {
                    sources: CancellationSources {
                        caller: Some(listen.cancel_flag),
                        runtime: None,
                    },
                    deadline_ms: elapsed_millis(self.seams.clock).saturating_add(remaining),
                },
            },
            PostAuthorization {
                lifecycle: self.lifecycle,
                access: AuthEffectAccess {
                    access: Access::Unrestricted,
                    runtime_generation: 0,
                    target: Target::ToolServer(&name),
                },
                retry_policy: AuthRetryPolicy::Safe,
                environment: self.environment,
            },
            unguarded(),
        )
        .await
        .map_err(|error| refusal_for(&error))?;
        Ok(answer.response.body)
    }
}

#[async_trait(?Send)]
impl HttpListener for ModernHttpListener<'_> {
    async fn listen(&self, listen: HttpListen<'_>) -> Result<String, ListenerRefusalError> {
        let mut held = self.server.take();
        let outcome = match held.as_deref_mut() {
            Some(server) => self.listen_on(server, listen).await,
            None => Err(already_listening()),
        };
        self.server.set(held);
        outcome
    }
}

#[cfg(test)]
mod tests;
