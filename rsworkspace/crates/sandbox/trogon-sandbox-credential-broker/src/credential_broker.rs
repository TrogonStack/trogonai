use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_nats::jetstream;
use tracing::{info, warn};
use trogon_sandbox_contract::{
    CredentialAck, CredentialAuditEvent, CredentialError, CredentialId, CredentialIssueRequest,
    CredentialIssueResponse, CredentialProvider, CredentialRevokeRequest, CredentialRotateRequest, CredentialScope,
    LeaseRecord, ShortLivedToken, TenantId, TokenId, WorkloadGrantRequest, WorkloadGrantResponse,
};
use trogon_workload_identity::ConfidentialHop;

use crate::{
    AuditLogger, BrokerSetupError, CommittedPolicyStore, CredentialMaterial, CredentialStore, CredentialStoreError,
    CredentialSummary, FenceMode, FenceRefusalError, GitCredential, GitCredentialBinding, JetStreamAuditLogger,
    KmsProvider, NatsKvCommittedPolicies, NatsKvCredentialStore, NatsKvTokenStore, TokenStore, WorkloadGrants,
    check_fence,
};

fn backend(error: impl std::fmt::Display) -> CredentialError {
    CredentialError::Backend {
        message: error.to_string(),
    }
}

/// Stores provider credentials and issues short-lived scoped tokens from them.
pub struct CredentialBroker {
    pub credentials: Arc<dyn CredentialStore>,
    pub tokens: Arc<dyn TokenStore>,
    pub audit: Arc<dyn AuditLogger>,
    policies: Option<Arc<dyn CommittedPolicyStore>>,
    fence_mode: FenceMode,
    grants: Option<WorkloadGrants>,
}

impl CredentialBroker {
    pub fn new(
        credentials: Arc<dyn CredentialStore>,
        tokens: Arc<dyn TokenStore>,
        audit: Arc<dyn AuditLogger>,
    ) -> Self {
        Self {
            credentials,
            tokens,
            audit,
            policies: None,
            fence_mode: FenceMode::default(),
            grants: None,
        }
    }

    /// A broker over NATS: credential and token buckets, the audit stream and the committed-policy bucket.
    pub async fn jetstream(
        jetstream: jetstream::Context,
        kms: Arc<dyn KmsProvider>,
        fence_mode: FenceMode,
    ) -> Result<Self, BrokerSetupError> {
        let credentials = NatsKvCredentialStore::new(jetstream.clone(), kms);
        let tokens = NatsKvTokenStore::new(NatsKvTokenStore::open_bucket(&jetstream).await?);
        let audit = JetStreamAuditLogger::new(jetstream.clone()).await?;
        let policies = NatsKvCommittedPolicies::new(NatsKvCommittedPolicies::open_bucket(&jetstream).await?);
        Ok(Self::new(Arc::new(credentials), Arc::new(tokens), Arc::new(audit))
            .with_policy_fence(Arc::new(policies), fence_mode))
    }

    /// Resolves fenced requests against `policies` and applies `mode` to requests that carry no fence. Without a
    /// store, any request that does carry a fence is refused.
    pub fn with_policy_fence(mut self, policies: Arc<dyn CommittedPolicyStore>, mode: FenceMode) -> Self {
        self.policies = Some(policies);
        self.fence_mode = mode;
        self
    }

    /// Sets how an unfenced request is treated without changing the store.
    pub fn with_fence_mode(mut self, mode: FenceMode) -> Self {
        self.fence_mode = mode;
        self
    }

    pub(crate) fn signs_grants(&self) -> bool {
        self.grants.is_some()
    }

    /// Signs Workload Authorization Grants with `grants`. Without it every grant request is refused.
    pub fn with_grants(mut self, grants: WorkloadGrants) -> Self {
        self.grants = Some(grants);
        self
    }

    /// Signs a grant for `agent` of `tenant` once `identity`, the caller's JWT-SVID, attests that agent over `hop`;
    /// see [`BrokerService::grant`](crate::BrokerService::grant).
    pub async fn grant(
        &self,
        tenant: &TenantId,
        agent: &str,
        identity: Option<&str>,
        hop: Option<&ConfidentialHop>,
        request: &WorkloadGrantRequest,
    ) -> Result<WorkloadGrantResponse, CredentialError> {
        let now = SystemTime::now();
        let grants = self.grants.as_ref().ok_or_else(|| CredentialError::ScopeDenied {
            message: "this broker signs no grants".to_string(),
        })?;
        let (spiffe_id, subject, response) = grants.issue(tenant, agent, identity, hop, request, now).await?;
        info!(%tenant, %subject, %spiffe_id, resource = %request.resource, "signed workload authorization grant");
        self.audit(CredentialAuditEvent::GrantIssued {
            tenant: tenant.clone(),
            subject,
            resource: request.resource.clone(),
            audience: request.audience.clone(),
            expires_at: response.expires_at,
            at: now,
        })
        .await;
        Ok(response)
    }

    pub async fn issue(
        &self,
        provider: CredentialProvider,
        tenant: &TenantId,
        request: CredentialIssueRequest,
    ) -> Result<CredentialIssueResponse, CredentialError> {
        if provider == CredentialProvider::Git || matches!(request.scope, CredentialScope::GitRepository { .. }) {
            return Err(GitCredentialBinding::denied());
        }
        let (credential_id, token_value) = self.scoped_material(provider, tenant, &request).await?;
        let issued = self
            .tokens
            .issue(&credential_id, &request.scope, request.ttl_seconds)
            .await
            .map_err(backend)?;
        let response = CredentialIssueResponse {
            token_id: issued.token_id,
            token: token_value,
            expires_at: issued.expires_at,
        };
        self.audit(CredentialAuditEvent::Issued {
            tenant: tenant.clone(),
            credential_id: credential_id.clone(),
            token_id: response.token_id.clone(),
            scope: request.scope,
            ttl_seconds: request.ttl_seconds,
            requester: request.requester,
            at: SystemTime::now(),
        })
        .await;
        info!(%provider, %tenant, token_id = %response.token_id, %credential_id, "issued credential token");
        Ok(response)
    }

    /// Issue on the host after the caller has resolved the current lease record and its trusted binding.
    pub async fn issue_git_credential(
        &self,
        record: &LeaseRecord,
        binding: &GitCredentialBinding,
        request: CredentialIssueRequest,
    ) -> Result<GitCredential, CredentialError> {
        let now = SystemTime::now();
        binding.authorize(record, &request, now)?;
        let (credential_id, token) = self
            .scoped_material(CredentialProvider::Git, &binding.tenant, &request)
            .await?;
        let expires_at = now + Duration::from_secs(u64::from(request.ttl_seconds.get()));
        self.check_request_fence(CredentialProvider::Git, &binding.tenant, &request)
            .await?;
        if expires_at <= SystemTime::now() {
            return Err(GitCredentialBinding::denied());
        }
        self.audit(CredentialAuditEvent::GitIssued {
            tenant: binding.tenant.clone(),
            credential_id,
            lease_id: binding.attempt.lease_id.clone(),
            provider: binding.attempt.provider,
            worker_id: binding.attempt.target.worker_id.clone(),
            attempt_id: binding.attempt.target.attempt_id.clone(),
            epoch: binding.attempt.target.epoch,
            repository: binding.repository.clone(),
            operation: binding.operation,
            requester: request.requester,
            expires_at,
            at: now,
        })
        .await;
        Ok(GitCredential::new(token, expires_at))
    }

    async fn scoped_material(
        &self,
        provider: CredentialProvider,
        tenant: &TenantId,
        request: &CredentialIssueRequest,
    ) -> Result<(CredentialId, ShortLivedToken), CredentialError> {
        self.check_request_fence(provider, tenant, request).await?;
        let credential_id = self
            .credentials
            .resolve_pull_secret(provider, &request.pull_secret_id)
            .await
            .map_err(backend)?;
        let material = self
            .credentials
            .get_material(provider, tenant, &credential_id)
            .await
            .map_err(|_| CredentialError::NotFound {
                message: "credential not found".to_string(),
            })?;
        let token_value = material
            .issue_for_scope(&request.scope)
            .map_err(|error| CredentialError::ScopeDenied {
                message: error.to_string(),
            })?;
        Ok((credential_id, token_value))
    }

    async fn check_request_fence(
        &self,
        provider: CredentialProvider,
        tenant: &TenantId,
        request: &CredentialIssueRequest,
    ) -> Result<(), CredentialError> {
        check_fence(
            self.policies.as_deref(),
            self.fence_mode,
            tenant,
            request.fence.as_ref(),
            &request.pull_secret_id,
        )
        .await
        .map_err(|refusal| {
            if refusal == FenceRefusalError::Missing {
                warn!(%provider, %tenant, "refused an unfenced credential request");
            }
            CredentialError::PolicyFenceRefused {
                message: refusal.to_string(),
            }
        })
    }

    pub async fn revoke(&self, request: CredentialRevokeRequest) -> Result<CredentialAck, CredentialError> {
        self.tokens.revoke(&request.token_id).await.map_err(backend)?;
        self.audit(CredentialAuditEvent::Revoked {
            token_id: request.token_id.clone(),
            reason: request.reason,
            at: SystemTime::now(),
        })
        .await;
        info!(token_id = %request.token_id, "revoked credential token");
        Ok(CredentialAck { message: None })
    }

    pub async fn rotate(
        &self,
        provider: CredentialProvider,
        tenant: &TenantId,
        request: CredentialRotateRequest,
        material: CredentialMaterial,
    ) -> Result<CredentialAck, CredentialError> {
        let version = self
            .credentials
            .rotate_credential(provider, tenant, &request.credential_id, &material)
            .await
            .map_err(backend)?;
        Ok(self.audit_rotated(provider, &request.credential_id, version).await)
    }

    /// Re-seals a stored credential for its own tenant under a fresh data key.
    pub async fn reencrypt(
        &self,
        provider: CredentialProvider,
        request: CredentialRotateRequest,
    ) -> Result<CredentialAck, CredentialError> {
        let version = self
            .credentials
            .reencrypt_credential(provider, &request.credential_id)
            .await
            .map_err(backend)?;
        Ok(self.audit_rotated(provider, &request.credential_id, version).await)
    }

    pub async fn validate_token(&self, token_id: &TokenId) -> Result<(), CredentialError> {
        self.tokens.validate(token_id).await.map(|_| ())
    }

    pub async fn store_credential(
        &self,
        provider: CredentialProvider,
        tenant: &TenantId,
        credential_id: &CredentialId,
        material: CredentialMaterial,
    ) -> Result<u32, CredentialStoreError> {
        self.credentials
            .put_credential(provider, tenant, credential_id, &material)
            .await
    }

    pub async fn list_credentials(
        &self,
        provider: CredentialProvider,
    ) -> Result<Vec<CredentialSummary>, CredentialStoreError> {
        self.credentials.list_credentials(provider).await
    }

    async fn audit_rotated(
        &self,
        provider: CredentialProvider,
        credential_id: &CredentialId,
        version: u32,
    ) -> CredentialAck {
        self.audit(CredentialAuditEvent::Rotated {
            credential_id: credential_id.clone(),
            new_version: version,
            at: SystemTime::now(),
        })
        .await;
        info!(%provider, %credential_id, version, "rotated credential");
        CredentialAck {
            message: Some(format!("version {version}")),
        }
    }

    /// Records an event. A failure is logged and does not fail the request the event describes.
    async fn audit(&self, event: CredentialAuditEvent) {
        if let Err(error) = self.audit.emit(event).await {
            warn!(%error, "failed to emit credential audit event");
        }
    }
}
