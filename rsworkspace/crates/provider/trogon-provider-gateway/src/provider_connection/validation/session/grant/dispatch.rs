use axum::body::Bytes;
use axum::http::{
    Request, StatusCode, Uri,
    header::{ACCEPT, CONTENT_TYPE},
};
use trogon_credential_domain::AuditCorrelationId;
use trogon_secrets_client::ReleaseClient;
use trogon_std::time::SystemClock;

use super::*;
use crate::provider_connection::{
    credential_release::ModelCredentialRelease,
    transport::{ProviderResponse, ProviderTransport, ProviderTransportError},
    validation::constants::OPENAI_RESPONSES_URI,
};

#[cfg(not(test))]
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);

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
    #[error("the provider did not return a successful event stream")]
    Response,
}

/// Raw SSE bytes for the trusted host driver. The host must interpret the
/// terminal event before reporting completion to the guest.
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
    P: SessionAdmissionLease + 'static,
{
    /// Admit and send once using the model service's native release client.
    /// Never call admit separately or retry an uncertain dispatch.
    pub async fn dispatch(
        &self,
        invocation: &PrimaryInvocation<'_>,
        proof: &PrimaryProof,
        client: ReleaseClient<async_nats::Client, SystemClock>,
    ) -> Result<PrimaryStream<L::Lease, P>, DispatchError> {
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
            ProviderTransport::prepare(&Uri::from_static(OPENAI_RESPONSES_URI), PROVIDER_TIMEOUT).await
        })
        .await
    }

    pub(in crate::provider_connection::validation::session) async fn dispatch_using(
        &self,
        invocation: &PrimaryInvocation<'_>,
        proof: &PrimaryProof,
        client: ReleaseClient<async_nats::Client, SystemClock>,
        preflight: impl Future<Output = Result<ProviderTransport, ProviderTransportError>>,
    ) -> Result<PrimaryStream<L::Lease, P>, DispatchError> {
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
        if binding.pin != self.route.credential {
            self.revoke();
            return Err(GrantError::Denied.into());
        }
        let uri = Uri::from_static(OPENAI_RESPONSES_URI);
        let request = Request::post(&uri)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "text/event-stream")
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
        let is_stream = types
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"));
        if response.status() != StatusCode::OK || !is_stream || types.next().is_some() {
            return Err(DispatchError::Response);
        }
        Ok(PrimaryStream {
            lifetime: self.lifetime.clone(),
            response: Some(response),
        })
    }
}
