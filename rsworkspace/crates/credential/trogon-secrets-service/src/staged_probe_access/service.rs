use std::time::SystemTime;

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_std::time::EpochClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef,
};
use trogonai_secrets_exchange_proto::v1alpha1::{
    ResolveForTrustedUseRequest, SealedAccess, resolve_for_trusted_use_request,
};

use super::{
    AdmittedStagedProbe, OpenedStagedProbe, StagedProbeAccessError, StagedProbeAuthority, StagedProbeCaller,
    StagedProbeMaterial, StagedProbeStage, StagedProbeStageSource,
};
use crate::broker_material::{BrokerMaterialError, TokenSetValidity, ValidityPolicy};
use crate::constants::RELEASE_TTL_BOUND;
use crate::stage_custody::staged_secret_ref_for_attempt;
use crate::{RequesterXkey, Sealer};

/// Resolves one attempt-scoped identity-probe access token.
///
/// Every authority and material read is repeated after the first asynchronous
/// open. The sealed reply is emitted only if the caller, registered xkey,
/// exact attempt/stage/correlation, stage metadata and key state are still the
/// same. The refresh token is never returned.
pub struct StagedProbeAccessService<A, T, M, S, C> {
    authority: A,
    stages: T,
    material: M,
    sealer: S,
    clock: C,
    validity: ValidityPolicy,
}

impl<A, T, M, S, C> StagedProbeAccessService<A, T, M, S, C>
where
    A: StagedProbeAuthority,
    T: StagedProbeStageSource,
    M: StagedProbeMaterial,
    S: Sealer,
    C: EpochClock,
{
    pub fn new(authority: A, stages: T, material: M, sealer: S, clock: C) -> Self {
        Self {
            authority,
            stages,
            material,
            sealer,
            clock,
            validity: bounded_validity(ValidityPolicy::new(RELEASE_TTL_BOUND, super::STAGED_PROBE_EXPIRY_SKEW)),
        }
    }

    pub fn with_validity(mut self, validity: ValidityPolicy) -> Self {
        self.validity = bounded_validity(validity);
        self
    }

    pub async fn resolve(
        &self,
        caller: &StagedProbeCaller,
        request: ResolveForTrustedUseRequest,
    ) -> Result<SealedAccess, StagedProbeAccessError> {
        let attempt = match request.authorization.as_ref() {
            Some(resolve_for_trusted_use_request::Authorization::AttemptRef(attempt)) => (**attempt).clone(),
            // This route never serves grant/MCP authorization.
            _ => return Err(StagedProbeAccessError::Denied),
        };
        if request.force_refresh
            || request.min_bundle_generation != 0
            || request.delivery_profile.is_some()
            || request.execution_ref.is_set()
            || request.resolve_request_id.is_some()
        {
            return Err(StagedProbeAccessError::Denied);
        }
        let correlation_id = request
            .correlation_id
            .as_option()
            .cloned()
            .ok_or(StagedProbeAccessError::Denied)?;
        if !valid_correlation(&correlation_id) {
            return Err(StagedProbeAccessError::Denied);
        }
        let requester_xkey = request
            .requester_xkey
            .as_option()
            .ok_or(StagedProbeAccessError::Denied)?;
        let requester_xkey =
            RequesterXkey::parse(&requester_xkey.public_key).map_err(|_| StagedProbeAccessError::Denied)?;
        let attempt_ref = attempt
            .attempt
            .as_option()
            .cloned()
            .ok_or(StagedProbeAccessError::Denied)?;
        let staged_bundle_ref = attempt
            .staged_bundle_ref
            .as_option()
            .cloned()
            .ok_or(StagedProbeAccessError::Denied)?;
        validate_attempt_shape(&attempt_ref, &staged_bundle_ref)?;

        let now = self.clock.system_time();
        let admitted = self.authority.admit(caller, &attempt, &correlation_id).await?;
        self.verify_admission(
            caller,
            &attempt_ref,
            &staged_bundle_ref,
            &correlation_id,
            &requester_xkey,
            &admitted,
            now,
        )?;

        let stage = self
            .stages
            .current(&admitted, now)
            .await?
            .ok_or(StagedProbeAccessError::Denied)?;
        let opened = self.material.open(&admitted, &stage).await?;

        // The stage, key or registration can change while the store and KSM
        // reads are in flight. Re-read every authority immediately before the
        // only operation that emits material, then open the staged envelope
        // once more so a key veto cannot be raced.
        let now = self.clock.system_time();
        self.authority.recheck(&admitted).await?;
        let current_stage = self
            .stages
            .current(&admitted, now)
            .await?
            .ok_or(StagedProbeAccessError::Denied)?;
        if current_stage != stage {
            return Err(StagedProbeAccessError::Denied);
        }
        let reopened = self.material.open(&admitted, &current_stage).await?;
        if !same_material(&opened, &reopened) {
            return Err(StagedProbeAccessError::Integrity);
        }
        if reopened.access_token.as_str().len() > super::MAX_STAGED_ACCESS_TOKEN_BYTES {
            return Err(StagedProbeAccessError::Integrity);
        }
        let now = self.clock.system_time();
        self.verify_admission(
            caller,
            &attempt_ref,
            &staged_bundle_ref,
            &correlation_id,
            &requester_xkey,
            &admitted,
            now,
        )?;
        let valid_until = self.valid_until(&reopened, &admitted, &current_stage, now)?;
        let sealed = self
            .sealer
            .seal(&reopened.access_token, &admitted.worker_xkey)
            .map_err(|error| StagedProbeAccessError::Internal(error.to_string()))?;
        Ok(SealedAccess {
            xkey_sealed_value: sealed.into_bytes(),
            bundle_generation: super::STAGED_PROBE_BUNDLE_GENERATION,
            valid_until: MessageField::some(Timestamp::from(valid_until)),
            delivery_profile: None,
        })
    }

    #[allow(clippy::too_many_arguments, reason = "each argument is one exact authorization fact")]
    fn verify_admission(
        &self,
        caller: &StagedProbeCaller,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef,
        correlation_id: &AuditCorrelationId,
        requester_xkey: &RequesterXkey,
        admitted: &AdmittedStagedProbe,
        now: SystemTime,
    ) -> Result<(), StagedProbeAccessError> {
        if &admitted.caller != caller
            || caller.tenant() != &admitted.tenant
            || attempt_ref != &admitted.attempt_ref
            || staged_bundle_ref != &admitted.staged_bundle_ref
            || correlation_id != &admitted.correlation_id
            || requester_xkey != &admitted.worker_xkey
            || admitted.attempt_expires_at <= now
            || admitted.stage_written_at > now
        {
            return Err(StagedProbeAccessError::Denied);
        }
        admitted
            .attempt_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .filter(|project| !project.value.is_empty())
            .ok_or(StagedProbeAccessError::Denied)?;
        Ok(())
    }

    fn valid_until(
        &self,
        opened: &OpenedStagedProbe,
        admitted: &AdmittedStagedProbe,
        stage: &StagedProbeStage,
        now: SystemTime,
    ) -> Result<SystemTime, StagedProbeAccessError> {
        let valid = TokenSetValidity::until(&opened.access_expiry, now, self.validity).map_err(map_validity)?;
        // A staged token is usable only while its attempt and stage are open;
        // the probe must run inside that window even when the provider token
        // lives longer.
        let valid = valid.min(admitted.attempt_expires_at).min(stage.expires_at);
        if valid <= now {
            return Err(StagedProbeAccessError::Denied);
        }
        Ok(valid)
    }
}

fn validate_attempt_shape(
    attempt_ref: &AuthorizationAttemptRef,
    staged_bundle_ref: &trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef,
) -> Result<(), StagedProbeAccessError> {
    let attempt_id = attempt_ref
        .attempt_id
        .as_option()
        .filter(|attempt_id| !attempt_id.value.is_empty())
        .ok_or(StagedProbeAccessError::Denied)?;
    attempt_ref
        .resource_parent
        .as_option()
        .and_then(|parent| parent.project_id.as_option())
        .filter(|project| !project.value.is_empty())
        .ok_or(StagedProbeAccessError::Denied)?;
    let expected_ref = staged_secret_ref_for_attempt(attempt_id);
    if staged_bundle_ref.secret.as_option() != Some(&expected_ref)
        || staged_bundle_ref.version != super::STAGED_PROBE_STORE_VERSION
    {
        return Err(StagedProbeAccessError::Denied);
    }
    Ok(())
}

fn valid_correlation(correlation: &AuditCorrelationId) -> bool {
    !correlation.value.is_empty()
        && correlation.value.len() <= 128
        && correlation.value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'.' | b'_' | b':' | b'/' | b'@' | b'+' | b'~' | b'[' | b']' | b'-'
                )
        })
}

fn same_material(first: &OpenedStagedProbe, second: &OpenedStagedProbe) -> bool {
    first.access_token.as_str() == second.access_token.as_str()
        && first.access_expiry == second.access_expiry
        && first.bundle_generation == second.bundle_generation
}

fn map_validity(error: BrokerMaterialError) -> StagedProbeAccessError {
    match error {
        BrokerMaterialError::RefreshRequired => StagedProbeAccessError::Denied,
        BrokerMaterialError::IntegrityFailure => StagedProbeAccessError::Integrity,
        BrokerMaterialError::Internal => StagedProbeAccessError::Internal("validity policy is invalid".to_owned()),
        _ => StagedProbeAccessError::Internal("staged validity could not be computed".to_owned()),
    }
}

fn bounded_validity(validity: ValidityPolicy) -> ValidityPolicy {
    ValidityPolicy::new(validity.max_local.min(RELEASE_TTL_BOUND), validity.expiry_skew)
}
