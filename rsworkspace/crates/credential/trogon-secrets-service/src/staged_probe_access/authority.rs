use std::future::Future;
use std::time::SystemTime;

use buffa::MessageField;
use trogon_credential_domain::RuntimeServiceId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_exchange_proto::v1alpha1::AttemptRef;

use super::StagedProbeAccessError;
use crate::account_identity::{AccountIdentityAuthority, AccountIdentityCaller, AccountIdentityMethod, AuthorityError};
use crate::stage_custody::{StageCaller, StageMethod};
use crate::{ReleaseCaller, RequesterXkey, TenantAccount};

/// The caller read from the protected `ResolveForTrustedUse` subject.
///
/// The tenant is the subject's first token and the service is the literal
/// `service.{id}` principal. Nothing in the payload participates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedProbeCaller {
    tenant: TenantAccount,
    service: RuntimeServiceId,
}

impl StagedProbeCaller {
    pub fn from_subject(subject: &str) -> Result<Self, StagedProbeAccessError> {
        let tokens: Vec<&str> = subject.split('.').collect();
        let [
            tenant,
            "secrets",
            "v1",
            kind,
            id,
            "SecretExchangeService",
            "ResolveForTrustedUse",
        ] = tokens[..]
        else {
            return Err(StagedProbeAccessError::Denied);
        };
        let caller = ReleaseCaller::from_route_tokens(tenant, kind, id).map_err(|_| StagedProbeAccessError::Denied)?;
        Ok(Self {
            tenant: caller.tenant().clone(),
            service: caller.runtime_service().clone(),
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn service(&self) -> &RuntimeServiceId {
        &self.service
    }
}

/// The custody-internal registered connections-service identity used when the
/// existing stage context source needs a [`StageCaller`].
///
/// It is construction-time configuration, never derived from the probe
/// request. The context source is a custody read; the probe worker's own
/// authority remains the only request authorization.
#[derive(Clone, Debug)]
pub struct RegisteredStageCaller(StageCaller);

impl RegisteredStageCaller {
    pub fn new(tenant: &TenantAccount, service: &RuntimeServiceId) -> Result<Self, StagedProbeAccessError> {
        let subject = format!(
            "{tenant}.secrets.v1.service.{}.SecretExchangeService.{}",
            service.as_str(),
            StageMethod::GetStagedTokenBundle.name()
        );
        StageCaller::from_subject(&subject, StageMethod::GetStagedTokenBundle)
            .map(Self)
            .map_err(|_| StagedProbeAccessError::Internal("registered stage caller is invalid".to_owned()))
    }

    pub fn as_stage_caller(&self) -> &StageCaller {
        &self.0
    }
}

/// The live facts admitted for one identity-probe resolve.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedStagedProbe {
    pub caller: StagedProbeCaller,
    pub tenant: TenantAccount,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub correlation_id: AuditCorrelationId,
    pub attempt_expires_at: SystemTime,
    pub stage_written_at: SystemTime,
    pub worker_xkey: RequesterXkey,
}

/// Live authority for the registered identity-probe worker.
///
/// Implementations must fail closed and must make `recheck` a fresh
/// authoritative read, not a replay of cached admission.
pub trait StagedProbeAuthority: Send + Sync {
    fn admit(
        &self,
        caller: &StagedProbeCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<AdmittedStagedProbe, StagedProbeAccessError>> + Send;

    /// Re-reads the caller, attempt, stage version, correlation and xkey pin
    /// after material I/O, before custody emits the sealed value.
    fn recheck(
        &self,
        admitted: &AdmittedStagedProbe,
    ) -> impl Future<Output = Result<(), StagedProbeAccessError>> + Send;
}

/// Adapts the existing account-identity authority, which already owns the
/// registered identity-probe worker and its registered xkey.
#[derive(Clone, Debug)]
pub struct AccountIdentityStagedProbeAuthority<A> {
    inner: A,
}

impl<A> AccountIdentityStagedProbeAuthority<A> {
    pub fn new(inner: A) -> Self {
        Self { inner }
    }
}

impl<A> StagedProbeAuthority for AccountIdentityStagedProbeAuthority<A>
where
    A: AccountIdentityAuthority,
{
    async fn admit(
        &self,
        caller: &StagedProbeCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<AdmittedStagedProbe, StagedProbeAccessError> {
        let attempt_ref = attempt.attempt.as_option().ok_or(StagedProbeAccessError::Denied)?;
        let staged_bundle_ref = attempt
            .staged_bundle_ref
            .as_option()
            .ok_or(StagedProbeAccessError::Denied)?;
        let identity_caller = identity_caller(caller)?;
        let worker = self
            .inner
            .admit_probe(&identity_caller, attempt, correlation_id)
            .await
            .map_err(map_authority)?;
        if !worker.attempt.probe_supported || &worker.attempt.tenant != caller.tenant() {
            return Err(StagedProbeAccessError::Denied);
        }
        let admitted = AdmittedStagedProbe {
            caller: caller.clone(),
            tenant: worker.attempt.tenant,
            attempt_ref: worker.attempt.attempt_ref,
            staged_bundle_ref: worker.attempt.staged_bundle_ref,
            correlation_id: worker.attempt.correlation_id,
            attempt_expires_at: worker.attempt.attempt_expires_at,
            stage_written_at: worker.attempt.stage_written_at,
            worker_xkey: worker.worker_xkey,
        };
        if admitted.attempt_ref != *attempt_ref || admitted.staged_bundle_ref != *staged_bundle_ref {
            return Err(StagedProbeAccessError::Denied);
        }
        Ok(admitted)
    }

    async fn recheck(&self, admitted: &AdmittedStagedProbe) -> Result<(), StagedProbeAccessError> {
        let attempt = AttemptRef {
            attempt: MessageField::some(admitted.attempt_ref.clone()),
            staged_bundle_ref: MessageField::some(admitted.staged_bundle_ref.clone()),
        };
        let current = self.admit(&admitted.caller, &attempt, &admitted.correlation_id).await?;
        if current == *admitted {
            Ok(())
        } else {
            Err(StagedProbeAccessError::Denied)
        }
    }
}

/// `AccountIdentityCaller` is the same registered probe-worker identity used by
/// `FingerprintAccountIdentity`; its method tag only validates the subject
/// shape and is not retained. Build that shape from the already verified
/// caller rather than accepting anything from the request.
fn identity_caller(caller: &StagedProbeCaller) -> Result<AccountIdentityCaller, StagedProbeAccessError> {
    let subject = format!(
        "{}.secrets.v1.service.{}.SecretExchangeService.{}",
        caller.tenant(),
        caller.service().as_str(),
        AccountIdentityMethod::FingerprintAccountIdentity.name()
    );
    AccountIdentityCaller::from_subject(&subject, AccountIdentityMethod::FingerprintAccountIdentity)
        .map_err(|_| StagedProbeAccessError::Denied)
}

fn map_authority(error: AuthorityError) -> StagedProbeAccessError {
    match error {
        AuthorityError::Denied | AuthorityError::ProbeUnsupported => StagedProbeAccessError::Denied,
        AuthorityError::Unavailable(owner) => StagedProbeAccessError::Unavailable(owner.description()),
    }
}
