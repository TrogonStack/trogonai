use std::sync::Arc;

use serde::Serialize;
use trogon_sandbox_contract::{
    CredentialAckOutcome, CredentialIssueOutcome, CredentialIssueRequest, CredentialProvider, CredentialRevokeRequest,
    CredentialRotateRequest, TenantId, WorkloadGrantOutcome, WorkloadGrantRequest,
};

use trogon_workload_identity::ConfidentialHop;

use crate::constants::{GRANT_PREFIX, ISSUE_PREFIX, ROTATE_PREFIX};
use crate::{CredentialBroker, ServiceError};

fn encode(value: &impl Serialize) -> Result<Vec<u8>, ServiceError> {
    serde_json::to_vec(value).map_err(ServiceError::Encode)
}

/// Serves the credential broker over NATS request and reply.
///
/// Each handler takes the request subject and payload and returns the reply payload. A refusal by the broker is
/// part of the reply; an error here means the request itself was malformed.
pub struct BrokerService {
    pub(crate) broker: Arc<CredentialBroker>,
}

impl BrokerService {
    pub fn new(broker: Arc<CredentialBroker>) -> Self {
        Self { broker }
    }

    /// Issues a token for the provider and tenant the subject names.
    pub async fn issue(&self, subject: &str, payload: &[u8]) -> Result<Vec<u8>, ServiceError> {
        let rest = subject
            .strip_prefix(ISSUE_PREFIX)
            .ok_or(ServiceError::UnexpectedSubject)?;
        let (provider, tenant) = rest.split_once('.').ok_or(ServiceError::MissingTenant)?;
        let provider: CredentialProvider = provider.parse()?;
        let tenant = TenantId::new(tenant)?;
        let request: CredentialIssueRequest = serde_json::from_slice(payload)?;
        let outcome = match self.broker.issue(provider, &tenant, request).await {
            Ok(response) => CredentialIssueOutcome::Ok(response),
            Err(error) => CredentialIssueOutcome::Err(error),
        };
        encode(&outcome)
    }

    /// Signs a Workload Authorization Grant for the agent the subject names,
    /// `sandbox.credentials.grant.{tenant}.agent.{agent}` (the principal position of ADR#0082).
    ///
    /// The agent comes from the subject alone; the payload cannot name one. Two checks must both pass before the
    /// broker signs: deployments give each agent's NATS user publish permission on its own subject only, and
    /// `identity`, the JWT-SVID from the [`WORKLOAD_IDENTITY_HEADER`](trogon_sandbox_contract::WORKLOAD_IDENTITY_HEADER)
    /// header, must attest that agent (see [`WorkloadAttestation`](crate::WorkloadAttestation)). `hop` is the NATS
    /// connection's [`ConfidentialHop::nats_tls_required`]; without it every grant is refused.
    pub async fn grant(
        &self,
        subject: &str,
        payload: &[u8],
        identity: Option<&str>,
        hop: Option<&ConfidentialHop>,
    ) -> Result<Vec<u8>, ServiceError> {
        let rest = subject
            .strip_prefix(GRANT_PREFIX)
            .ok_or(ServiceError::UnexpectedSubject)?;
        let mut tokens = rest.split('.');
        let (Some(tenant), Some("agent"), Some(agent), None) =
            (tokens.next(), tokens.next(), tokens.next(), tokens.next())
        else {
            return Err(ServiceError::MissingAgent);
        };
        let tenant = TenantId::new(tenant)?;
        let request: WorkloadGrantRequest = serde_json::from_slice(payload)?;
        let outcome = match self.broker.grant(&tenant, agent, identity, hop, &request).await {
            Ok(response) => WorkloadGrantOutcome::Ok(response),
            Err(error) => WorkloadGrantOutcome::Err(error),
        };
        encode(&outcome)
    }

    pub async fn revoke(&self, payload: &[u8]) -> Result<Vec<u8>, ServiceError> {
        let request: CredentialRevokeRequest = serde_json::from_slice(payload)?;
        let outcome = match self.broker.revoke(request).await {
            Ok(ack) => CredentialAckOutcome::Ok(ack),
            Err(error) => CredentialAckOutcome::Err(error),
        };
        encode(&outcome)
    }

    /// Re-encrypts a stored credential of the provider the subject names.
    pub async fn rotate(&self, subject: &str, payload: &[u8]) -> Result<Vec<u8>, ServiceError> {
        let provider = subject
            .strip_prefix(ROTATE_PREFIX)
            .ok_or(ServiceError::UnexpectedSubject)?
            .trim_end_matches('.');
        let provider: CredentialProvider = provider.parse()?;
        let request: CredentialRotateRequest = serde_json::from_slice(payload)?;
        let outcome = match self.broker.reencrypt(provider, request).await {
            Ok(ack) => CredentialAckOutcome::Ok(ack),
            Err(error) => CredentialAckOutcome::Err(error),
        };
        encode(&outcome)
    }
}
