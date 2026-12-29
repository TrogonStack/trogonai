use super::super::oauth::OAuthReply;
use axum::body::Bytes;
use axum::http::{
    Request, StatusCode, Uri,
    header::{ACCEPT, CONTENT_TYPE},
};
use trogon_credential_domain::AuditCorrelationId;
use trogon_secrets_client::ReleaseClient;
use trogon_std::time::SystemClock;

#[cfg(not(test))]
use super::super::constants::PROVIDER_TIMEOUT;
use super::*;
use crate::provider_connection::{
    credential_release::ModelCredentialRelease,
    transport::{ProviderResponse, ProviderTransport, ProviderTransportError},
    validation::constants::OPENAI_RESPONSES_URI,
};

#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error(transparent)]
    Admission(#[from] GrantError),
    #[error("provider egress preflight failed")]
    Preflight,
    #[error("custody did not authorize the pinned credential")]
    Custody,
    #[error("dispatch was interrupted and the provider outcome is unknown")]
    OutcomeUnknown,
    #[error("the provider did not return the expected response")]
    Response,
}

impl PrimaryTarget {
    pub(super) fn direct_endpoint(&self) -> Result<(Uri, &'static str), GrantError> {
        match self {
            Self::Responses => Ok((Uri::from_static(OPENAI_RESPONSES_URI), "text/event-stream")),
            Self::ChatCompletions(uri, _) => Ok((uri.clone(), "text/event-stream")),
            Self::AnthropicMessages(uri) => Ok((uri.clone(), "text/event-stream")),
            Self::GoogleGemini(uri) => Ok((uri.clone(), "application/json")),
            Self::Converse(uri) | Self::InvokeModel(uri) => Ok((uri.clone(), "application/json")),
            Self::OAuth(_) | Self::OAuthStream(_) => Err(GrantError::Denied),
        }
    }
}

/// Raw provider bytes. The trusted host verifies the terminal response
/// before reporting completion to the guest.
pub struct PrimaryStream<L, P> {
    lifetime: Arc<GrantLifetime<L, P>>,
    response: Option<ProviderResponse>,
}

impl<L: SessionAdmissionLease, P: SessionAdmissionLease> PrimaryStream<L, P> {
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, DispatchError> {
        let response = self.response.as_mut().ok_or(DispatchError::OutcomeUnknown)?;
        match self.lifetime.while_live(response.chunk()).await {
            Ok(Ok(chunk)) => Ok(chunk),
            _ => {
                self.response.take();
                Err(DispatchError::OutcomeUnknown)
            }
        }
    }
}

impl<S, A, C, E, L, P> PrimaryGrant<S, A, C, E, L, P>
where
    S: StreamRead<SessionKey>,
    A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
    C: SessionFactCodec,
    E: ReadyEvidenceReader,
    L: ReadyLaunchAuthority,
    L::Lease: 'static,
    A::Lease: 'static,
    P: SessionAdmissionLease + 'static,
{
    /// Admit the same bytes that the relay will sign and send. The grant
    /// stays consumed if delivery or the final authority check is uncertain.
    pub(super) async fn dispatch_oauth(
        &self,
        invocation: &PrimaryInvocation<'_>,
        proof: &PrimaryProof,
    ) -> Result<OAuthReply, DispatchError> {
        let (protocol, streaming) = match self.ticket.target {
            PrimaryTarget::OAuth(protocol) => (protocol, false),
            PrimaryTarget::OAuthStream(protocol) => (protocol, true),
            _ => return Err(GrantError::Denied.into()),
        };
        if !matches!(self.route.credential, RouteCredential::OAuth(_)) {
            return Err(GrantError::Denied.into());
        }
        let relay = &self.routes.oauth.as_ref().ok_or(GrantError::Denied)?.relay;
        let model = &self.route.identity.primary().route.provider_model.value;
        self.admit(invocation, proof).await?;
        self.revalidate_invocation(invocation.id).await?;
        let result = self
            .lifetime
            .while_live(relay.dispatch(invocation, model, protocol, streaming))
            .await
            .map_err(|_| DispatchError::OutcomeUnknown)?;
        self.revalidate_invocation(invocation.id)
            .await
            .map_err(|_| DispatchError::OutcomeUnknown)?;
        result.map_err(|_| DispatchError::OutcomeUnknown)
    }

    /// Admit and send once using the model service's native release client.
    /// Never call admit separately or retry an uncertain dispatch.
    pub async fn dispatch(
        &self,
        invocation: &PrimaryInvocation<'_>,
        proof: &PrimaryProof,
        client: ReleaseClient<async_nats::Client, SystemClock>,
    ) -> Result<PrimaryStream<super::super::ReadyLease<L::Lease, A::Lease>, P>, DispatchError> {
        #[cfg(not(test))]
        let (uri, _) = self.ticket.target.direct_endpoint()?;
        self.dispatch_using(invocation, proof, client, async {
            #[cfg(test)]
            {
                self.transport
                    .lock()
                    .ok()
                    .and_then(|mut transport| transport.take())
                    .ok_or(ProviderTransportError::ClientInitializationFailed)
            }
            #[cfg(not(test))]
            ProviderTransport::prepare(&uri, PROVIDER_TIMEOUT).await
        })
        .await
    }

    pub(in crate::provider_connection::validation::session) async fn dispatch_using(
        &self,
        invocation: &PrimaryInvocation<'_>,
        proof: &PrimaryProof,
        client: ReleaseClient<async_nats::Client, SystemClock>,
        preflight: impl Future<Output = Result<ProviderTransport, ProviderTransportError>>,
    ) -> Result<PrimaryStream<super::super::ReadyLease<L::Lease, A::Lease>, P>, DispatchError> {
        let (uri, accept) = self.ticket.target.direct_endpoint()?;
        let RouteCredential::Static(pin) = &self.route.credential else {
            return Err(GrantError::Denied.into());
        };
        self.admit(invocation, proof).await?;
        let transport = self
            .lifetime
            .while_live(preflight)
            .await?
            .map_err(|_| DispatchError::Preflight)?;
        let identity = &self.route.identity;
        let binding = self
            .lifetime
            .while_live(
                self.routes
                    .check_binding(&identity.project_id().value, &identity.primary().route),
            )
            .await?
            .map_err(GrantError::Route)?;
        if &binding.pin != pin || binding.target != self.ticket.target {
            self.revoke();
            return Err(GrantError::Denied.into());
        }
        let request = Request::post(&uri)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, accept)
            .body(invocation.body.to_vec())
            .map_err(|_| GrantError::Request)?;
        let correlation = AuditCorrelationId::new(invocation.id.to_string()).map_err(|_| GrantError::Request)?;
        let release = ModelCredentialRelease::new(binding.mappings, client);
        let authorized = self
            .lifetime
            .while_live(release.authorize_pinned_request(
                &binding.key,
                &binding.state,
                &uri,
                correlation,
                request,
                (binding.pin.version(), binding.pin.credential_digest()),
            ))
            .await?
            .map_err(|_| DispatchError::Custody)?;
        let authorized = if matches!(self.ticket.target, PrimaryTarget::AnthropicMessages(_)) {
            authorized.with_anthropic_version()
        } else {
            authorized
        };

        // A release may overlap Session cancellation or provider revocation.
        self.revalidate_invocation(invocation.id).await?;
        let guard = Arc::downgrade(&self.lifetime);
        let response = self
            .lifetime
            .while_live(transport.send_guarded(
                authorized,
                Arc::new(move || guard.upgrade().is_some_and(|grant| grant.require_live().is_ok())),
            ))
            .await
            .map_err(|_| DispatchError::OutcomeUnknown)?
            .map_err(|_| DispatchError::OutcomeUnknown)?;
        let mut types = response.headers().get_all(CONTENT_TYPE).iter();
        let expected_media = types
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|media| media.trim().eq_ignore_ascii_case(accept));
        if response.status() != StatusCode::OK || !expected_media || types.next().is_some() {
            return Err(DispatchError::Response);
        }
        Ok(PrimaryStream {
            lifetime: self.lifetime.clone(),
            response: Some(response),
        })
    }
}
