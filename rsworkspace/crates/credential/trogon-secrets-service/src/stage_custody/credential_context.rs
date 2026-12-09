//! Production credential context for authorization-code staging.
//!
//! The staged write needs a token type, an attribution fence and two audit
//! correlations that the committed attempt schema does not carry. This module
//! derives them from the attempt's immutable write-ahead facts: the
//! `StartCodeExchange` transition has already committed `exchange_origin`
//! before any provider byte can leave, and no later transition rewrites it.
//!
//! The derivation is a pure function of tenant, project, attempt, caller and
//! exchange origin. A retry and a recovery therefore resolve the same values
//! without a process-local counter, a request-supplied value or a fallback
//! constant. The actual write exclusion remains the staged path's create-only
//! CAS and the staged stream's `NoStream` genesis precondition.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use trogon_credential_domain::{AuditCorrelationId as StoreAuditCorrelationId, RuntimeServiceId};
use trogonai_proto::connections::authorization_attempts::v1alpha1::{AuthorizationAttemptPhase, ExchangeOrigin};
use trogonai_proto::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, ProjectResourceParent,
};

use super::material_adapter::{
    AttemptStageHistory, StageCallerIdentity, StageCredentialContext, StageCredentialContextSource,
    StageMaterialAdapterError,
};
use super::ports::StageCaller;
use crate::TenantAccount;

const PROVIDER_TOKEN_TYPE: &str = "Bearer";
const FENCE_DOMAIN: &[u8] = b"trogonai.secrets.exchange.stage-fence.v1";
const AUDIT_CORRELATION_DOMAIN: &[u8] = b"trogonai.secrets.exchange.stage-audit.v1";
const STORE_CORRELATION_DOMAIN: &[u8] = b"trogonai.secrets.exchange.stage-store.v1";

/// Resolves the exact staging credential context from protected attempt
/// history.
///
/// The configured tenant, project and caller are checked before the attempt
/// read. The attempt must be the exact requested attempt and must already
/// carry the write-ahead `exchange_origin`; a missing or mismatched fact fails
/// closed instead of manufacturing context.
#[derive(Clone)]
pub struct AttemptStageCredentialContextSource<A> {
    tenant: TenantAccount,
    parent: ProjectResourceParent,
    caller: StageCallerIdentity,
    attempts: A,
}

impl<A> AttemptStageCredentialContextSource<A> {
    pub fn new(tenant: TenantAccount, parent: ProjectResourceParent, caller: StageCallerIdentity, attempts: A) -> Self {
        Self {
            tenant,
            parent,
            caller,
            attempts,
        }
    }
}

impl<A> StageCredentialContextSource for AttemptStageCredentialContextSource<A>
where
    A: AttemptStageHistory,
{
    async fn credential_context(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StageCredentialContext, StageMaterialAdapterError> {
        if caller.tenant() != &self.tenant
            || caller.service() != &self.caller.service
            || self.caller.tenant != self.tenant
            || attempt_ref.resource_parent.as_option() != Some(&self.parent)
        {
            return Err(StageMaterialAdapterError::Context);
        }
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        let project_id = self
            .parent
            .project_id
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        if attempt_id.value.is_empty() || project_id.value.is_empty() {
            return Err(StageMaterialAdapterError::Context);
        }

        let attempt = self
            .attempts
            .attempt(&self.tenant, attempt_ref)
            .await?
            .ok_or(StageMaterialAdapterError::Context)?;
        if attempt.attempt_id.as_option() != Some(attempt_id)
            || attempt.resource_parent.as_option() != Some(&self.parent)
        {
            return Err(StageMaterialAdapterError::Context);
        }
        let phase = attempt.phase.as_known().ok_or(StageMaterialAdapterError::Context)?;
        if !matches!(
            phase,
            AuthorizationAttemptPhase::Exchanging
                | AuthorizationAttemptPhase::OutcomeUnknown
                | AuthorizationAttemptPhase::Completed
                | AuthorizationAttemptPhase::Failed
        ) {
            return Err(StageMaterialAdapterError::Context);
        }
        let origin = attempt
            .exchange_origin
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        if origin.host.is_empty() || origin.port == 0 {
            return Err(StageMaterialAdapterError::Context);
        }
        let target = attempt.target.as_option().ok_or(StageMaterialAdapterError::Context)?;
        if target.resource_parent.as_option() != Some(&self.parent) {
            return Err(StageMaterialAdapterError::Context);
        }
        let connection_id = target
            .connection_id
            .as_option()
            .ok_or(StageMaterialAdapterError::Context)?;
        if connection_id.value.is_empty() {
            return Err(StageMaterialAdapterError::Context);
        }

        let parts = ContextParts {
            tenant: &self.tenant,
            project_id: &project_id.value,
            attempt_id,
            connection_id,
            service: &self.caller.service,
            origin,
        };
        Ok(StageCredentialContext {
            caller: self.caller.clone(),
            attempt_ref: attempt_ref.clone(),
            token_type: provider_token_type(),
            fence: derive_fence(&parts)?,
            audit_correlation_id: AuditCorrelationId {
                value: derive_correlation("audit", AUDIT_CORRELATION_DOMAIN, &parts),
            },
            store_correlation_id: StoreAuditCorrelationId::new(derive_correlation(
                "store",
                STORE_CORRELATION_DOMAIN,
                &parts,
            ))
            .map_err(|_| StageMaterialAdapterError::Context)?,
        })
    }
}

struct ContextParts<'a> {
    tenant: &'a TenantAccount,
    project_id: &'a str,
    attempt_id: &'a AuthorizationAttemptId,
    connection_id: &'a ConnectionId,
    service: &'a RuntimeServiceId,
    origin: &'a ExchangeOrigin,
}

impl ContextParts<'_> {
    fn digest(&self, domain: &[u8]) -> [u8; 32] {
        let mut digest = Sha256::new();
        absorb(&mut digest, domain);
        absorb(&mut digest, self.tenant.as_str().as_bytes());
        absorb(&mut digest, self.project_id.as_bytes());
        absorb(&mut digest, self.attempt_id.value.as_bytes());
        absorb(&mut digest, self.connection_id.value.as_bytes());
        absorb(&mut digest, self.service.as_str().as_bytes());
        absorb(&mut digest, self.origin.host.as_bytes());
        absorb(&mut digest, &self.origin.port.to_be_bytes());
        digest.finalize().into()
    }
}

fn absorb(digest: &mut Sha256, value: &[u8]) {
    digest.update((value.len() as u64).to_be_bytes());
    digest.update(value);
}

/// The reviewed authorization-code response contract accepts only Bearer, in
/// either the selected response-field form or the documented omission form.
/// This is the canonical RFC 6750 spelling, not a value read back from the
/// provider response or the incoming exchange request.
fn provider_token_type() -> String {
    PROVIDER_TOKEN_TYPE.to_owned()
}

fn derive_fence(parts: &ContextParts<'_>) -> Result<u64, StageMaterialAdapterError> {
    let digest = parts.digest(FENCE_DOMAIN);
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    match u64::from_be_bytes(bytes) {
        0 => Err(StageMaterialAdapterError::Context),
        fence => Ok(fence),
    }
}

fn derive_correlation(tag: &str, domain: &[u8], parts: &ContextParts<'_>) -> String {
    let digest = parts.digest(domain);
    format!("stage.{tag}.{}", URL_SAFE_NO_PAD.encode(&digest[..16]))
}

#[cfg(test)]
mod tests;
