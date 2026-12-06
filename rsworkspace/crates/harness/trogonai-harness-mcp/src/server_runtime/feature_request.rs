//! One feature request in flight: what it is asked against, what comes back,
//! and who is told when it ends.

use trogonai_harness_host::Environment;

use crate::auth_effects::AuthEffectAccess;
use crate::call_result::{CallStatus, InputOrigin};
use crate::contract::McpTransport;
use crate::elicitation;
use crate::feature_cache::{CacheKey, CacheKeyInput, CacheScope, Capability, Digest, build_cache_key};
use crate::features::common::Protocol as FeatureProtocol;
use crate::protocol_negotiation::{LEGACY_PROTOCOL_VERSION, MODERN_PROTOCOL_VERSION, Protocol as StdioProtocol};
use crate::runtime::{ContinuationTerminal, InputResponder};
use crate::server_runtime::credential_lifecycle::{
    CredentialError, CredentialLifecycle, current_auth_identity_for_access,
};
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::server::McpServer;

/// A later page was produced under a different authenticated identity than the
/// pages before it, so the two cannot be stitched into one catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the authenticated identity changed while paginating")]
pub struct AuthIdentityChangedDuringPaginationError;

/// Folds one page's authenticated identity into the identity the whole catalog
/// is being produced under.
///
/// The first page that names an identity settles it. A page that names nothing
/// is accepted whatever came before, because a public page pins no identity.
///
/// # Errors
///
/// Returns [`AuthIdentityChangedDuringPaginationError`] when a page names an
/// identity that disagrees with a page already folded in.
pub fn accept_page_identity(
    producing: &mut Option<Digest>,
    incoming: Option<Digest>,
) -> Result<(), AuthIdentityChangedDuringPaginationError> {
    let Some(page) = incoming else {
        return Ok(());
    };
    match *producing {
        Some(identity) if identity != page => Err(AuthIdentityChangedDuringPaginationError),
        Some(_) => Ok(()),
        None => {
            *producing = Some(page);
            Ok(())
        }
    }
}

/// How a call ending in `status` leaves a run of questions that was put to a
/// person.
///
/// A call that ran, however it answered, finished the questions. A call that
/// broke off or is still waiting on answers abandoned them.
pub const fn terminal_outcome_for_call_status(status: CallStatus) -> ContinuationTerminal {
    match status {
        CallStatus::Success | CallStatus::ToolFailure => ContinuationTerminal::Completed,
        CallStatus::ProtocolFailure | CallStatus::InputRequired => ContinuationTerminal::Abandoned,
    }
}

/// Whoever has to be told how a legacy run of questions ended.
///
/// The legacy wire asks its questions through errors rather than through
/// server requests, so nothing on the wire says when the run is over. The
/// runtime says so instead, through this.
#[derive(Clone, Copy)]
pub struct LegacyDirectTerminal<'call> {
    /// Who put the questions to a person.
    pub responder: &'call dyn InputResponder,
    /// Which call they were asked from the middle of.
    pub origin: InputOrigin<'call>,
}

impl std::fmt::Debug for LegacyDirectTerminal<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyDirectTerminal")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl LegacyDirectTerminal<'_> {
    /// Tells the responder how the run ended.
    pub fn finish(self, outcome: ContinuationTerminal) {
        self.responder.continuation_terminal(&self.origin, outcome);
    }
}

/// What a server answered one feature request with.
#[derive(Debug)]
pub struct FeatureResponse<'call> {
    /// The response frame, as it came off the wire.
    pub body: String,
    /// Which authenticated identity the server answered, when it named one.
    pub auth_identity: Option<Digest>,
    legacy_terminal: Option<LegacyDirectTerminal<'call>>,
}

impl<'call> FeatureResponse<'call> {
    /// A response carrying nothing but a body.
    #[must_use]
    pub const fn new(body: String) -> Self {
        Self {
            body,
            auth_identity: None,
            legacy_terminal: None,
        }
    }

    /// Attaches whoever has to be told how a legacy run of questions ended.
    #[must_use]
    pub const fn with_legacy_terminal(mut self, terminal: LegacyDirectTerminal<'call>) -> Self {
        self.legacy_terminal = Some(terminal);
        self
    }

    /// Whether a legacy run is still waiting to be told how it ended.
    #[must_use]
    pub const fn has_legacy_terminal(&self) -> bool {
        self.legacy_terminal.is_some()
    }

    /// Tells the attached responder how the run ended, once.
    ///
    /// A response with nothing attached, or one already finished, does nothing.
    pub fn finish_legacy(&mut self, outcome: ContinuationTerminal) {
        if let Some(terminal) = self.legacy_terminal.take() {
            terminal.finish(outcome);
        }
    }
}

impl Drop for FeatureResponse<'_> {
    fn drop(&mut self) {
        self.finish_legacy(ContinuationTerminal::Abandoned);
    }
}

/// A legacy question that has to be put to a person, and who can put it.
#[derive(Clone, Copy)]
pub struct LegacyElicitationSpec<'call> {
    /// Who can put the question, when anyone can.
    pub responder: Option<&'call dyn InputResponder>,
    /// The call the question is being asked from the middle of.
    pub operation: elicitation::Operation<'call>,
}

impl std::fmt::Debug for LegacyElicitationSpec<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyElicitationSpec")
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

/// Everything about a connected server that decides how a feature request is
/// spelled and where its answer is cached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerProtocolIdentity<'server> {
    /// What names the server.
    pub name: &'server str,
    /// The revision the two sides settled on, empty until they have.
    pub negotiated_protocol_version: &'server str,
    /// The revision a stdio server was found to speak.
    pub stdio_protocol: StdioProtocol,
}

impl ServerProtocolIdentity<'_> {
    /// Which revision the feature calls are spelled in.
    ///
    /// A server that negotiated the modern revision speaks it whatever was
    /// discovered about it beforehand. Anything else falls back to what the
    /// stdio handshake found, and an unfinished handshake counts as legacy.
    #[must_use]
    pub fn feature_protocol(&self) -> FeatureProtocol {
        if self.negotiated_protocol_version == MODERN_PROTOCOL_VERSION {
            return FeatureProtocol::Modern;
        }
        match self.stdio_protocol {
            StdioProtocol::Modern => FeatureProtocol::Modern,
            StdioProtocol::Legacy | StdioProtocol::Unselected => FeatureProtocol::Legacy,
        }
    }

    /// The revision a cache key is partitioned by.
    ///
    /// An unfinished negotiation still has to name something, so the discovered
    /// stdio revision stands in for it.
    #[must_use]
    pub fn cache_protocol_version(&self) -> &str {
        if !self.negotiated_protocol_version.is_empty() {
            return self.negotiated_protocol_version;
        }
        if self.stdio_protocol == StdioProtocol::Modern {
            MODERN_PROTOCOL_VERSION
        } else {
            LEGACY_PROTOCOL_VERSION
        }
    }

    /// Where one feature answer is cached, given the identity it was fetched
    /// under.
    #[must_use]
    pub fn cache_key(
        &self,
        capability: Capability,
        normalized_arguments: &str,
        scope: CacheScope,
        auth_identity: Digest,
    ) -> CacheKey {
        build_cache_key(CacheKeyInput {
            server_identity: self.name,
            protocol_version: self.cache_protocol_version(),
            capability,
            normalized_arguments,
            scope,
            auth_identity,
        })
    }
}

/// What one feature answer is being looked up under, apart from the server it
/// is being looked up on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeatureCacheRequest<'call> {
    /// Which feature was asked for.
    pub capability: Capability,
    /// The arguments the request was made with, spelled the one way the cache
    /// compares them.
    pub normalized_arguments: &'call str,
    /// Whether the answer is one caller's to see or everybody's.
    pub scope: CacheScope,
}

/// Where a feature answer belongs in the cache, worked out for the caller
/// asking now.
///
/// A private answer off a remote server is partitioned by the credential the
/// request would go out carrying, so working the key out means settling that
/// credential first. Everything else shares one partition: a public answer is
/// the same answer whoever asks, and every caller of a child process the runtime started
/// is the same caller, so neither needs a credential resolved to be filed.
///
/// # Errors
///
/// Returns whatever settling the credential returned, which is also how a
/// caller holding no authority over this server is refused.
pub async fn current_feature_cache_key(
    server: &mut McpServer,
    request: FeatureCacheRequest<'_>,
    lifecycle: &CredentialLifecycle<'_>,
    access: AuthEffectAccess<'_>,
    environment: &dyn Environment,
    now_ms: i64,
) -> Result<CacheKey, CredentialError> {
    let auth_identity = if request.scope == CacheScope::Private && server.config.transport != McpTransport::Stdio {
        current_auth_identity_for_access(server, lifecycle, access, environment, now_ms).await?
    } else {
        auth_identity_for_headers(&[])
    };
    let identity = ServerProtocolIdentity {
        name: server.config.name.as_str(),
        negotiated_protocol_version: server.connection.negotiated_protocol_version.as_str(),
        stdio_protocol: server.stdio_protocol,
    };
    Ok(identity.cache_key(
        request.capability,
        request.normalized_arguments,
        request.scope,
        auth_identity,
    ))
}

#[cfg(test)]
mod tests;
