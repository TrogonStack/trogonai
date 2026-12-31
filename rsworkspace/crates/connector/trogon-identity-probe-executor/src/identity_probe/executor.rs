use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use trogonai_proto::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef, ConnectorReleaseRef, ProviderAccountIdentityInput, ProviderSubjectKind,
};
use trogonai_proto::secrets::exchange::v1alpha1::{
    self as exchange_v1, AccountIdentityReceipt, FingerprintAccountIdentityRequest, resolve_for_trusted_use_request,
};
use trogonai_proto::secrets::v1alpha1::SecretVersionRef;

use super::ports::{
    AuditAcceptanceState, AuthorizedIdentityProbe, IdentityCustody, IdentityProbeAudit, IdentityProbeAuditRequest,
    IdentityProbeAuthority, IdentityProviderTransport, IdentityReceiptReader, StagedAccessResolver,
};
use super::profile::{self, ReviewedProfile};
use super::response::parse_identity;
use super::worker::{IdentityProbeWorker, OpenedStagedAccess};
use trogon_connector_control::authorization_attempts::{
    AccountIdentity, IdentityError, IdentityProbeRequest, ProbedIdentity, post_exchange_correlation,
};

mod constants;

use constants::MAX_PROBE_AGE;

/// The registered trusted executor for a release-reviewed identity
/// probe. It has no ordinary runtime-use route.
pub struct IdentityProbeExecutor<A, U, R, P, C, Q> {
    worker: IdentityProbeWorker,
    authority: A,
    audit: U,
    resolver: R,
    provider: P,
    custody: C,
    receipts: Q,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl<A, U, R, P, C, Q> IdentityProbeExecutor<A, U, R, P, C, Q>
where
    A: IdentityProbeAuthority,
    U: IdentityProbeAudit,
    R: StagedAccessResolver,
    P: IdentityProviderTransport,
    C: IdentityCustody,
    Q: IdentityReceiptReader,
{
    pub fn new(
        worker: IdentityProbeWorker,
        authority: A,
        audit: U,
        resolver: R,
        provider: P,
        custody: C,
        receipts: Q,
    ) -> Self {
        Self {
            worker,
            authority,
            audit,
            resolver,
            provider,
            custody,
            receipts,
            clock: Arc::new(system_epoch_seconds),
        }
    }

    #[must_use]
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn worker_public_key(&self) -> String {
        self.worker.key.public_key()
    }

    fn now(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs((self.clock)().max(0) as u64)
    }

    fn validate_authorization(
        &self,
        request: &IdentityProbeRequest,
        authorized: &AuthorizedIdentityProbe,
        now: SystemTime,
    ) -> Result<(ConnectorReleaseRef, &'static ReviewedProfile), IdentityError> {
        if authorized.worker_id != self.worker.worker_id || authorized.worker_xkey != self.worker.key.public_key() {
            return Err(invalid("identity-probe worker registration does not match"));
        }
        if request.attempt_ref != authorized.attempt_ref
            || request.staged_bundle_ref != authorized.staged_bundle_ref
            || request.correlation_id != authorized.correlation_id
        {
            return Err(invalid("authorized identity-probe binding does not match the request"));
        }
        let attempt_id = request
            .attempt_ref
            .attempt_id
            .as_option()
            .ok_or_else(|| invalid("identity probe has no attempt id"))?;
        if request.correlation_id != post_exchange_correlation(attempt_id) {
            return Err(invalid("identity-probe correlation is not derived from the attempt"));
        }
        let release_ref = profile::release_ref(&authorized.connector_release)?;
        if request.connector_release != release_ref {
            return Err(invalid("authorized release does not match the request"));
        }
        if now >= authorized.attempt_expires_at || authorized.stage_written_at > now {
            return Err(invalid("identity-probe attempt is not open"));
        }
        let observed_at = request.observed_at.clone();
        let observed_at =
            SystemTime::try_from(observed_at).map_err(|_| invalid("identity probe observation time is invalid"))?;
        if observed_at < authorized.stage_written_at
            || observed_at > now
            || now.duration_since(observed_at).map_or(true, |age| age > MAX_PROBE_AGE)
        {
            return Err(invalid("identity probe observation is outside its admitted window"));
        }
        let profile = profile::validate_release(
            profile::profiles()?,
            &authorized.connector_release,
            &request.connector_release,
            &request.identity_probe,
            &authorized.issuer,
        )?;
        Ok((release_ref, profile))
    }

    fn audit_request(
        &self,
        authorized: &AuthorizedIdentityProbe,
        connector_release: ConnectorReleaseRef,
        now: SystemTime,
    ) -> IdentityProbeAuditRequest {
        IdentityProbeAuditRequest {
            context: authorized.audit.clone(),
            accepted_at: now,
            worker_id: self.worker.worker_id.clone(),
            attempt_ref: authorized.attempt_ref.clone(),
            staged_bundle_ref: authorized.staged_bundle_ref.clone(),
            connector_release,
            correlation_id: authorized.correlation_id.clone(),
        }
    }

    fn resolve_request(&self, authorized: &AuthorizedIdentityProbe) -> exchange_v1::ResolveForTrustedUseRequest {
        exchange_v1::ResolveForTrustedUseRequest {
            min_bundle_generation: 0,
            force_refresh: false,
            delivery_profile: None,
            execution_ref: Default::default(),
            resolve_request_id: None,
            correlation_id: authorized.correlation_id.clone().into(),
            requester_xkey: exchange_v1::RequesterXkey {
                public_key: self.worker.key.public_key(),
            }
            .into(),
            authorization: Some(resolve_for_trusted_use_request::Authorization::AttemptRef(Box::new(
                exchange_v1::AttemptRef {
                    attempt: authorized.attempt_ref.clone().into(),
                    staged_bundle_ref: authorized.staged_bundle_ref.clone().into(),
                },
            ))),
        }
    }

    fn validate_audit(
        &self,
        acceptance: &super::ports::IdentityProbeAuditAcceptance,
        authorized: &AuthorizedIdentityProbe,
    ) -> Result<(), IdentityError> {
        if acceptance.state != AuditAcceptanceState::Acknowledged
            || acceptance.worker_id != self.worker.worker_id
            || acceptance.attempt_ref != authorized.attempt_ref
            || acceptance.staged_bundle_ref != authorized.staged_bundle_ref
            || acceptance.correlation_id != authorized.correlation_id
        {
            return Err(invalid(
                "identity-probe audit was not acknowledged for the exact binding",
            ));
        }
        Ok(())
    }

    fn fingerprint_request(
        &self,
        authorized: &AuthorizedIdentityProbe,
        observed_at: buffa_types::google::protobuf::Timestamp,
        identity: &ProviderAccountIdentityInput,
    ) -> Result<FingerprintAccountIdentityRequest, IdentityError> {
        let probe = exchange_v1::AccountIdentityProbe {
            attempt_ref: exchange_v1::AttemptRef {
                attempt: authorized.attempt_ref.clone().into(),
                staged_bundle_ref: authorized.staged_bundle_ref.clone().into(),
            }
            .into(),
            connector_definition_digest: authorized
                .connector_release
                .definition_digest
                .as_option()
                .cloned()
                .ok_or_else(|| invalid("reviewed release has no definition digest"))?
                .into(),
            subject_kind: ProviderSubjectKind::App.into(),
            identity: identity.clone().into(),
            observed_at: observed_at.into(),
            correlation_id: authorized.correlation_id.clone().into(),
        };
        let sealed = self.worker.key.seal_probe(&probe, &self.worker.identity_custody_xkey)?;
        Ok(FingerprintAccountIdentityRequest {
            attempt_ref: exchange_v1::AttemptRef {
                attempt: authorized.attempt_ref.clone().into(),
                staged_bundle_ref: authorized.staged_bundle_ref.clone().into(),
            }
            .into(),
            xkey_sealed_probe: sealed,
            correlation_id: authorized.correlation_id.clone().into(),
        })
    }

    fn validate_receipt(
        &self,
        receipt: &AccountIdentityReceipt,
        authorized: &AuthorizedIdentityProbe,
        identity: &ProviderAccountIdentityInput,
        now: SystemTime,
    ) -> Result<(), IdentityError> {
        let expected_stage = exchange_v1::AttemptRef {
            attempt: authorized.attempt_ref.clone().into(),
            staged_bundle_ref: authorized.staged_bundle_ref.clone().into(),
        };
        if receipt.attempt_ref.as_option() != Some(&expected_stage) {
            return Err(invalid("custody receipt belongs to another attempt or stage"));
        }
        let account = receipt
            .provider_account
            .as_option()
            .ok_or_else(|| invalid("custody receipt has no provider account"))?;
        let fingerprint = account
            .fingerprint
            .as_option()
            .ok_or_else(|| invalid("custody receipt has no fingerprint"))?;
        let account_id = identity
            .account_id
            .as_option()
            .ok_or_else(|| invalid("probe identity has no account id"))?;
        let organization_id = identity
            .organization_id
            .as_option()
            .ok_or_else(|| invalid("probe identity has no organization id"))?;
        let valid_until = receipt
            .valid_until
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("custody receipt has no validity bound"))?;
        let valid_until =
            SystemTime::try_from(valid_until).map_err(|_| invalid("custody receipt validity is invalid"))?;
        if account.subject_kind.as_known() != Some(ProviderSubjectKind::App)
            || account.account_id.as_deref() != Some(account_id.value.as_str())
            || account.organization_id.as_deref() != Some(organization_id.value.as_str())
            || account.workspace_id.is_some()
            || account.installation_id.is_some()
            || fingerprint.generation == 0
            || fingerprint.value.len() != 32
            || receipt
                .claim_id
                .as_option()
                .is_none_or(|claim_id| claim_id.value.is_empty())
            || receipt.registry_epoch == 0
            || receipt.registry_revision == 0
            || valid_until <= now
            || valid_until > authorized.attempt_expires_at
        {
            return Err(invalid("custody receipt does not match the probed identity"));
        }
        Ok(())
    }
}

impl<A, U, R, P, C, Q> AccountIdentity for IdentityProbeExecutor<A, U, R, P, C, Q>
where
    A: IdentityProbeAuthority,
    U: IdentityProbeAudit,
    R: StagedAccessResolver,
    P: IdentityProviderTransport,
    C: IdentityCustody,
    Q: IdentityReceiptReader,
{
    async fn probe(&self, request: IdentityProbeRequest) -> Result<ProbedIdentity, IdentityError> {
        let now = self.now();
        let authorized = self.authority.authorize(&request).await?;
        let (connector_release, profile) = self.validate_authorization(&request, &authorized, now)?;

        let audit_request = self.audit_request(&authorized, connector_release, now);
        let acceptance = self.audit.accept(&audit_request).await?;
        self.validate_audit(&acceptance, &authorized)?;

        let resolve = self.resolve_request(&authorized);
        let sealed = self.resolver.resolve(resolve).await?;
        let opened = self
            .worker
            .key
            .open_access(&sealed, &self.worker.resolve_service_xkey, self.now())?;
        let identity = self.run_provider_probe(&opened, profile).await?;
        drop(opened);

        let fingerprint = self.fingerprint_request(&authorized, request.observed_at.clone(), &identity)?;
        let receipt = match self.custody.fingerprint(fingerprint).await {
            Ok(receipt) => receipt,
            Err(IdentityError::Unavailable(_)) => {
                return Err(IdentityError::ProbeFailed(
                    "identity fingerprint outcome is uncertain after the provider call".to_owned(),
                ));
            }
            Err(error) => return Err(error),
        };
        self.validate_receipt(&receipt, &authorized, &identity, self.now())?;
        drop(identity);

        Ok(ProbedIdentity {
            receipt,
            granted_scopes: None,
        })
    }

    async fn receipt(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<Option<AccountIdentityReceipt>, IdentityError> {
        self.receipts
            .receipt(attempt_ref, staged_bundle_ref, correlation_id)
            .await
    }
}

impl<A, U, R, P, C, Q> IdentityProbeExecutor<A, U, R, P, C, Q>
where
    P: IdentityProviderTransport,
    Q: IdentityReceiptReader,
{
    async fn run_provider_probe(
        &self,
        opened: &OpenedStagedAccess,
        profile: &'static ReviewedProfile,
    ) -> Result<ProviderAccountIdentityInput, IdentityError> {
        let outcome = match &profile.request {
            profile::ReviewedRequest::Graphql(query) => self.provider.post_graphql(query, opened.bearer()).await,
            profile::ReviewedRequest::HttpGet(destination) => {
                self.provider.get_identity(destination, opened.bearer()).await
            }
        };
        let response = match outcome {
            Ok(response) => response,
            Err(IdentityError::Unavailable(_)) => {
                return Err(IdentityError::ProbeFailed(
                    "provider identity outcome is uncertain".to_owned(),
                ));
            }
            Err(error) => return Err(error),
        };
        parse_identity(&response, opened.bearer(), profile)
    }
}

fn system_epoch_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs().min(i64::MAX as u64) as i64)
}

fn invalid(message: &'static str) -> IdentityError {
    IdentityError::Invalid(message.to_owned())
}
