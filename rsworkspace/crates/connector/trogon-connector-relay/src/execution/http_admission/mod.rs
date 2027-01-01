//! Trusted HTTP admission for Connector relay invocations.
//!
//! The boundary authenticates the supervisor's RFC 9421 proof with the
//! service-attested Ed25519 confirmation key, binds the exact method, target
//! URI, connection context and content, and atomically consumes the
//! invocation nonce in the relay's Decider journal. Only a claimed invocation
//! can be handed to the journaled executor.

mod attested_key;
mod context;
mod error;
mod resolver;
mod signature;

use std::{fmt, sync::Arc};

use tokio::sync::{mpsc, watch};
use trogon_aauth_verify::{SystemTimeSource, TimeSource};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, Digest, InvocationId, ProviderAccountRef, ProxyBindingRef,
};
use trogonai_connections_proto::access::v1alpha1::ProxyRequestContext;
use trogonai_credential_broker_proto::v1alpha1::{AcquisitionPurpose, ConnectorCredentialUse};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;

pub(crate) use super::journaled_http::ReplayStatus;
pub use attested_key::{AttestedConfirmationKey, AttestedKeyError, ConfirmationKeyring, ConfirmationKeyringError};
pub use context::ContextDecoderError;
pub use error::{HttpAdmissionFailure, HttpAdmissionSetupError, HttpProofError};
pub use resolver::{
    HttpGrantError, HttpGrantResolver, ResolvedHttpGrant, StaticHttpGrantResolver, WorkloadConfirmationKeyError,
    WorkloadConfirmationKeyFuture, WorkloadConfirmationKeySource,
};

use super::journaled_http::AdmittedHttpBinding;
use super::{AcceptanceAcknowledgement, AdmissionError, AdmittedInvocation, AuthorizedUse};
use crate::journal::{ClaimInvocation, RelayInvocationKey, RelayJournal};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResponseMode {
    Pending,
    ModelStream,
    Buffered(tokio::time::Instant),
}

#[derive(Clone, Debug)]
pub(crate) struct StreamSender {
    pub(crate) chunks: mpsc::Sender<Vec<u8>>,
    pub(crate) mode: watch::Sender<ResponseMode>,
}

impl StreamSender {
    pub(crate) fn mark_buffered(&self) {
        // EOF or a transfer error must not move an earlier classification.
        self.mode.send_if_modified(|mode| {
            if *mode != ResponseMode::ModelStream {
                return false;
            }
            *mode = ResponseMode::Buffered(tokio::time::Instant::now());
            true
        });
    }
}

pub(crate) fn stream_channel(capacity: usize) -> (StreamSender, mpsc::Receiver<Vec<u8>>) {
    let (chunks, receiver) = mpsc::channel(capacity);
    let (mode, _) = watch::channel(ResponseMode::Pending);
    (StreamSender { chunks, mode }, receiver)
}

/// Transport-neutral view of one inbound relay request.
///
/// `headers` must contain the received end-to-end fields, including the
/// relay proof fields. Host, framing and hop-by-hop fields belong to the
/// transport adapter and are not part of this boundary.
#[derive(Clone, Copy)]
pub struct HttpAdmissionRequest<'a> {
    method: &'a str,
    target_uri: &'a str,
    headers: &'a [(String, String)],
    body: &'a [u8],
    stream: Option<&'a StreamSender>,
}

impl fmt::Debug for HttpAdmissionRequest<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpAdmissionRequest")
            .field("header_count", &self.headers.len())
            .field("body_bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

impl<'a> HttpAdmissionRequest<'a> {
    #[must_use]
    pub const fn new(method: &'a str, target_uri: &'a str, headers: &'a [(String, String)], body: &'a [u8]) -> Self {
        Self {
            method,
            target_uri,
            headers,
            body,
            stream: None,
        }
    }

    pub(crate) fn with_stream_sender(mut self, sender: &'a StreamSender) -> Self {
        self.stream = Some(sender);
        self
    }

    pub(crate) fn stream_sender(&self) -> Option<&'a StreamSender> {
        self.stream
    }

    #[must_use]
    pub const fn method(&self) -> &'a str {
        self.method
    }

    #[must_use]
    pub const fn target_uri(&self) -> &'a str {
        self.target_uri
    }

    #[must_use]
    pub const fn headers(&self) -> &'a [(String, String)] {
        self.headers
    }

    #[must_use]
    pub const fn body(&self) -> &'a [u8] {
        self.body
    }
}

/// A request whose proof, context and content binding have all verified.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedHttpInvocation {
    context: ProxyRequestContext,
    invocation_id: InvocationId,
    binding_ref: ProxyBindingRef,
    binding: AdmittedHttpBinding,
}

impl VerifiedHttpInvocation {
    pub(crate) fn new(context: ProxyRequestContext, binding: AdmittedHttpBinding) -> Self {
        let invocation_id = context.invocation_id.as_option().cloned().unwrap_or_default();
        let binding_ref = context.binding_ref.as_option().cloned().unwrap_or_default();
        Self {
            context,
            invocation_id,
            binding_ref,
            binding,
        }
    }

    #[must_use]
    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    #[must_use]
    pub const fn binding_ref(&self) -> &ProxyBindingRef {
        &self.binding_ref
    }

    #[must_use]
    pub const fn context(&self) -> &ProxyRequestContext {
        &self.context
    }

    #[must_use]
    pub fn file_import_id(&self) -> Option<&FileImportId> {
        self.context.file_import_id.as_option()
    }

    #[must_use]
    pub fn provider_account(&self) -> Option<&ProviderAccountRef> {
        self.context.provider_account.as_option()
    }

    #[must_use]
    pub const fn binding(&self) -> &AdmittedHttpBinding {
        &self.binding
    }
}

/// A verified HTTP request whose nonce was consumed in the relay journal.
///
/// The value is single-use: handing it to
/// [`super::journaled_http::JournaledHttpExecutor::execute_claimed`] consumes
/// it. A second admission of the same invocation is refused by the journal's
/// create-only claim.
#[derive(Debug)]
pub struct AdmittedHttpRequest<'request> {
    key: RelayInvocationKey,
    context: ProxyRequestContext,
    invocation_id: InvocationId,
    binding_ref: ProxyBindingRef,
    binding: AdmittedHttpBinding,
    owner_fence: u64,
    request: HttpAdmissionRequest<'request>,
}

impl<'request> AdmittedHttpRequest<'request> {
    #[must_use]
    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    #[must_use]
    pub const fn binding_ref(&self) -> &ProxyBindingRef {
        &self.binding_ref
    }

    #[must_use]
    pub fn file_import_id(&self) -> Option<&FileImportId> {
        self.context.file_import_id.as_option()
    }

    #[must_use]
    pub fn provider_account(&self) -> Option<&ProviderAccountRef> {
        self.context.provider_account.as_option()
    }

    #[must_use]
    pub const fn owner_fence(&self) -> u64 {
        self.owner_fence
    }

    pub(crate) const fn key(&self) -> &RelayInvocationKey {
        &self.key
    }

    pub(crate) const fn binding(&self) -> &AdmittedHttpBinding {
        &self.binding
    }

    pub(crate) fn into_request(self) -> HttpAdmissionRequest<'request> {
        self.request
    }

    /// Joins the claimed invocation to the live grant and durable audit
    /// evidence required by the journaled executor.
    pub fn admit_invocation(
        &self,
        authorized_use: impl Into<AuthorizedUse>,
        credential_use: ConnectorCredentialUse,
        correlation_id: AuditCorrelationId,
        purpose: AcquisitionPurpose,
        acceptance: AcceptanceAcknowledgement,
    ) -> Result<AdmittedInvocation, AdmissionError> {
        let invocation = AdmittedInvocation::from_authorized(
            authorized_use.into(),
            credential_use,
            self.invocation_id().clone(),
            correlation_id,
            purpose,
            acceptance,
        )?;
        self.binding.authorize(&invocation)?;
        Ok(invocation)
    }
}

/// Verifies signed HTTP requests and consumes their invocation nonces.
pub struct HttpAdmission<J, R> {
    journal: J,
    tenant: String,
    grants: R,
    clock: Arc<dyn TimeSource>,
    context: context::ContextDecoder,
}

impl<J, R> HttpAdmission<J, R>
where
    R: HttpGrantResolver,
{
    /// Builds the boundary from a resolver over the grants this relay serves.
    pub fn with_resolver(journal: J, tenant: impl Into<String>, grants: R) -> Result<Self, HttpAdmissionSetupError> {
        let tenant = tenant.into();
        if tenant.is_empty() {
            return Err(HttpAdmissionSetupError::MissingTenant);
        }
        Ok(Self {
            journal,
            tenant,
            grants,
            clock: Arc::new(SystemTimeSource),
            context: context::ContextDecoder::new()?,
        })
    }

    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn TimeSource>) -> Self {
        self.clock = clock;
        self
    }

    #[must_use]
    pub const fn journal(&self) -> &J {
        &self.journal
    }

    #[must_use]
    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// Verifies the proof without consuming the invocation nonce.
    pub async fn verify(&self, request: &HttpAdmissionRequest<'_>) -> Result<VerifiedHttpInvocation, HttpProofError> {
        let parsed = signature::parse_request(request, &self.context)?;
        let resolved = self.grants.resolve(parsed.context()).await?;
        let grant_expires_at = resolved
            .binding()
            .grant_expires_at()
            .ok_or(HttpProofError::GrantExpiry)?;
        signature::verify_parsed(
            request,
            parsed,
            resolved.confirmation_key(),
            resolved.binding(),
            grant_expires_at,
            self.clock.now(),
        )
    }

    /// Verifies the request and atomically consumes `(grant, invocation)`.
    ///
    /// A duplicate returns [`HttpAdmissionFailure::Replay`]; a request whose
    /// proof fails is refused before the journal is touched.
    pub async fn admit<'request>(
        &self,
        request: &HttpAdmissionRequest<'request>,
        owner_fence: u64,
    ) -> Result<AdmittedHttpRequest<'request>, HttpAdmissionFailure<J::Error>>
    where
        J: RelayJournal,
    {
        if owner_fence == 0 {
            return Err(HttpAdmissionFailure::InvalidOwnerFence);
        }
        let verified = self.verify(request).await?;
        let binding = verified.binding().clone();
        let key = binding
            .journal_key(&self.tenant, verified.invocation_id())
            .map_err(|_| HttpAdmissionFailure::InvalidInvocation)?;
        let grant_expires_at = binding
            .grant_expires_at()
            .ok_or(HttpAdmissionFailure::InvalidInvocation)?;
        let claim = ClaimInvocation::new(key.clone(), binding.binding_id().value.as_str(), owner_fence)
            .map_err(|_| HttpAdmissionFailure::InvalidInvocation)?
            .with_max_acknowledged_expiry(grant_expires_at)
            .with_workload(binding.is_workload());
        match self.journal.claim(claim).await {
            Ok(()) => Ok(AdmittedHttpRequest {
                key,
                context: verified.context().clone(),
                invocation_id: verified.invocation_id().clone(),
                binding_ref: verified.binding_ref().clone(),
                binding,
                owner_fence,
                request: *request,
            }),
            Err(claim_error) => {
                let replay = match self.journal.load(&key).await {
                    Ok(state) => ReplayStatus::from_phase(state.phase()),
                    Err(_) => None,
                };
                match replay {
                    Some(status) => Err(HttpAdmissionFailure::Replay(status)),
                    None => Err(HttpAdmissionFailure::Journal(claim_error)),
                }
            }
        }
    }
}

impl<J> HttpAdmission<J, StaticHttpGrantResolver> {
    /// Builds the boundary for one configured grant.
    ///
    /// `attested_key` must come from the live grant's attested confirmation
    /// key, not from request input. `grant_thumbprint` and
    /// `grant_expires_at` are the corresponding live grant terms.
    pub fn new(
        journal: J,
        tenant: impl Into<String>,
        binding: AdmittedHttpBinding,
        attested_key: AttestedConfirmationKey,
        grant_thumbprint: &Digest,
        grant_expires_at: i64,
    ) -> Result<Self, HttpAdmissionSetupError> {
        if grant_expires_at <= 0 {
            return Err(HttpAdmissionSetupError::InvalidGrantExpiry);
        }
        let binding = binding.with_grant_expiry(grant_expires_at);
        let grants = StaticHttpGrantResolver::new(binding, attested_key, grant_thumbprint.clone())?;
        Self::with_resolver(journal, tenant, grants)
    }
}

#[cfg(test)]
mod tests;
