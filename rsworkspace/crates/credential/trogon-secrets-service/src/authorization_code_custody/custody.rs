use std::time::Duration;

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuthorizationAttemptRef;
use trogonai_secrets_credentials_proto::v1alpha1::TokenEndpointError;
use trogonai_secrets_exchange_proto::v1alpha1::ExchangeFailureReason;

use crate::capsule::{CapsuleError, CapsuleScope};
use crate::provider_grants::{ProviderGrantError, ProviderRefusal};
use crate::stage_custody::staged_secret_ref_for_attempt;

use super::admission::{
    AdmissionDenial, AdmittedAuthorizationCodeExchange, AuthorizationCodeAdmission, ExchangeCaller,
};
use super::ports::{
    AuthorizationCodeEffect, AuthorizationCodeEffectRequest, AuthorizationCodeStage, CapsuleConsumeFailure,
    ClaimOutcome, ExchangeClaim, ExchangeJournal, ExchangeOperationId, ExchangeRecord, ExchangeStateBinder,
    PkceCapsuleConsumer, RecordedExchangeFailure, SealedAuthorizationCodeOpener, SealedVerifierOpener,
    StageAuthorizationCodeRequest, StageFailure, StagedAuthorizationCode,
};

/// A typed exchange failure, mapped to `ExchangeFailure` on the wire.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExchangeFailure {
    pub reason: ExchangeFailureReason,
    pub provider_error: Option<TokenEndpointError>,
    pub retry_after: Option<Duration>,
}

impl ExchangeFailure {
    pub fn new(reason: ExchangeFailureReason) -> Self {
        Self {
            reason,
            provider_error: None,
            retry_after: None,
        }
    }

    pub fn denied() -> Self {
        Self::new(ExchangeFailureReason::Denied)
    }

    pub fn unavailable() -> Self {
        Self::new(ExchangeFailureReason::Unavailable)
    }

    pub fn outcome_unknown() -> Self {
        Self::new(ExchangeFailureReason::OutcomeUnknown)
    }

    fn from_recorded(recorded: RecordedExchangeFailure) -> Self {
        Self {
            reason: recorded.reason,
            provider_error: recorded.provider_error,
            retry_after: recorded.retry_after,
        }
    }

    fn to_recorded(&self) -> RecordedExchangeFailure {
        RecordedExchangeFailure {
            reason: self.reason,
            provider_error: self.provider_error,
            retry_after: self.retry_after,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExchangeOutcome {
    Staged(StagedAuthorizationCode),
    Failed(ExchangeFailure),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExchangeRecoveryOutcome {
    NotClaimed,
    Staged(StagedAuthorizationCode),
    Failed(ExchangeFailure),
    /// The stage could not be read, so the outcome is still unknown. No
    /// provider effect is permitted.
    OutcomeUnknown,
}

/// Runs the authorization-code custody transaction.
///
/// The order is fixed: admit, durably claim, open sealed code/state, bind the
/// state, consume the PKCE capsule, open the verifier, perform one provider
/// effect, then stage. A replay or an uncertain outcome never reaches the
/// provider effect.
pub struct AuthorizationCodeCustody<A, J, C, O, V, B, E, S> {
    admission: A,
    journal: J,
    capsules: C,
    code_opener: O,
    verifier_opener: V,
    state_binder: B,
    effects: E,
    stage: S,
}

impl<A, J, C, O, V, B, E, S> AuthorizationCodeCustody<A, J, C, O, V, B, E, S> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        admission: A,
        journal: J,
        capsules: C,
        code_opener: O,
        verifier_opener: V,
        state_binder: B,
        effects: E,
        stage: S,
    ) -> Self {
        Self {
            admission,
            journal,
            capsules,
            code_opener,
            verifier_opener,
            state_binder,
            effects,
            stage,
        }
    }
}

impl<A, J, C, O, V, B, E, S> AuthorizationCodeCustody<A, J, C, O, V, B, E, S>
where
    A: AuthorizationCodeAdmission,
    J: ExchangeJournal,
    C: PkceCapsuleConsumer,
    O: SealedAuthorizationCodeOpener,
    V: SealedVerifierOpener,
    B: ExchangeStateBinder,
    E: AuthorizationCodeEffect,
    S: AuthorizationCodeStage,
{
    pub async fn exchange(
        &self,
        caller: &ExchangeCaller,
        request: trogonai_secrets_exchange_proto::v1alpha1::ExchangeAuthorizationCodeRequest,
    ) -> ExchangeOutcome {
        let admitted = match self.admission.admit(caller, &request).await {
            Ok(admitted) => admitted,
            Err(AdmissionDenial::Denied) => return ExchangeOutcome::Failed(ExchangeFailure::denied()),
            Err(AdmissionDenial::Unavailable) => return ExchangeOutcome::Failed(ExchangeFailure::unavailable()),
        };
        let Some(attempt_id) = admitted
            .attempt()
            .attempt_id
            .as_option()
            .map(|attempt_id| attempt_id.value.clone())
        else {
            return ExchangeOutcome::Failed(ExchangeFailure::denied());
        };
        let operation_id = match ExchangeOperationId::for_attempt(&attempt_id) {
            Ok(operation_id) => operation_id,
            Err(_) => return ExchangeOutcome::Failed(ExchangeFailure::new(ExchangeFailureReason::Internal)),
        };
        let claim = ExchangeClaim {
            attempt_ref: admitted.attempt_ref(),
            operation_id,
        };
        let durable = match self.journal.claim(claim.clone()).await {
            Ok(ClaimOutcome::Claimed(durable)) => durable,
            Ok(ClaimOutcome::Existing(record)) => return self.existing(record).await,
            Err(_) => return ExchangeOutcome::Failed(ExchangeFailure::unavailable()),
        };

        let Some(capsule_ref) = admitted.capsule_ref().cloned() else {
            return self.fail(claim, ExchangeFailureReason::Denied).await;
        };
        let Some(redirect_uri) = admitted.redirect_uri().map(str::to_owned) else {
            return self.fail(claim, ExchangeFailureReason::Denied).await;
        };
        let scope = match capsule_scope(caller, &admitted) {
            Ok(scope) => scope,
            Err(()) => return self.fail(claim, ExchangeFailureReason::Denied).await,
        };

        let opened = match self
            .code_opener
            .open(admitted.caller(), &request.xkey_sealed_code, &request.xkey_sealed_state)
            .await
        {
            Ok(opened) => opened,
            Err(error) => {
                let reason = match self.code_opener.classify(&error) {
                    super::ports::OpenFailure::Denied => ExchangeFailureReason::Denied,
                    super::ports::OpenFailure::Unavailable => ExchangeFailureReason::Unavailable,
                    super::ports::OpenFailure::Integrity => ExchangeFailureReason::Internal,
                };
                return self.fail(claim, reason).await;
            }
        };
        match self.state_binder.bind(&admitted, &opened.state).await {
            Ok(()) => {}
            Err(super::ports::StateBindError::Denied) => {
                return self.fail(claim, ExchangeFailureReason::Denied).await;
            }
            Err(super::ports::StateBindError::Unavailable) => {
                return self.fail(claim, ExchangeFailureReason::Unavailable).await;
            }
        }

        let sealed_verifier = match self.capsules.consume(&capsule_ref, scope).await {
            Ok(sealed_verifier) => sealed_verifier,
            Err(CapsuleConsumeFailure::Invalid) => {
                return self.fail(claim, ExchangeFailureReason::Denied).await;
            }
            Err(CapsuleConsumeFailure::Custody(CapsuleError::Denied)) => {
                return self.fail(claim, ExchangeFailureReason::CapsuleUnavailable).await;
            }
            Err(CapsuleConsumeFailure::Custody(CapsuleError::Unavailable)) => {
                return self.fail(claim, ExchangeFailureReason::Unavailable).await;
            }
            Err(CapsuleConsumeFailure::Custody(CapsuleError::Integrity | CapsuleError::Internal)) => {
                return self.fail(claim, ExchangeFailureReason::Internal).await;
            }
        };
        let verifier = match self.verifier_opener.open(&sealed_verifier).await {
            Ok(verifier) => verifier,
            Err(error) => {
                let reason = match self.verifier_opener.classify(&error) {
                    super::ports::OpenFailure::Denied => ExchangeFailureReason::Denied,
                    super::ports::OpenFailure::Unavailable => ExchangeFailureReason::Unavailable,
                    super::ports::OpenFailure::Integrity => ExchangeFailureReason::Internal,
                };
                return self.fail(claim, reason).await;
            }
        };

        let profile = admitted.profile();
        let effect_request = AuthorizationCodeEffectRequest {
            intent: durable.intent(),
            token_endpoint: profile.token_endpoint.clone(),
            client_authentication: profile.client_authentication.clone(),
            code: opened.code,
            code_verifier: verifier,
            redirect_uri,
            resource: admitted.resource().map(|resource| resource.value.clone()),
            fixed_parameters: profile.fixed_parameters.clone(),
            response: profile.response.clone(),
        };
        let tokens = match self.effects.exchange(effect_request).await {
            Ok(tokens) => tokens,
            Err(error) => return self.provider_failure(claim, error).await,
        };

        let stage_request = StageAuthorizationCodeRequest {
            attempt_ref: admitted.attempt_ref(),
            connector_release: profile.connector_release.clone(),
            provider_app: profile.provider_app.clone(),
            issuer: profile.issuer.clone(),
            resource: admitted.resource().map(|resource| resource.value.clone()),
            requested_scopes: admitted.requested_scopes(),
            required_scopes: admitted.required_scopes(),
            scope_omission: profile.scope_omission,
            tokens,
            operation_id: claim.operation_id.clone(),
        };
        match self.stage.stage(stage_request).await {
            Ok(staged) if matches_staged_attempt(&staged, &claim.attempt_ref) => {
                let _ = self.journal.record_staged(&claim, staged.clone()).await;
                ExchangeOutcome::Staged(staged)
            }
            Ok(_) => {
                let _ = self.journal.record_outcome_unknown(&claim).await;
                ExchangeOutcome::Failed(ExchangeFailure::outcome_unknown())
            }
            Err(error) => match self.stage.classify(&error) {
                StageFailure::KeyDenied => self.fail(claim, ExchangeFailureReason::KeyDenied).await,
                StageFailure::Conflict | StageFailure::Unavailable | StageFailure::Internal => {
                    let _ = self.journal.record_outcome_unknown(&claim).await;
                    ExchangeOutcome::Failed(ExchangeFailure::outcome_unknown())
                }
            },
        }
    }

    /// Settles an uncertain exchange without a provider effect. A staged
    /// bundle wins; an authoritative absence makes the code spent and the
    /// exchange failed. A stage read that cannot answer stays unknown.
    pub async fn recover(&self, attempt_ref: &AuthorizationAttemptRef) -> ExchangeRecoveryOutcome {
        let record = match self.journal.load(attempt_ref).await {
            Ok(Some(record)) => record,
            Ok(None) => return ExchangeRecoveryOutcome::NotClaimed,
            Err(_) => return ExchangeRecoveryOutcome::OutcomeUnknown,
        };
        match record {
            ExchangeRecord::Staged { staged, .. } if matches_staged_attempt(&staged, attempt_ref) => {
                ExchangeRecoveryOutcome::Staged(staged)
            }
            ExchangeRecord::Staged { .. } => ExchangeRecoveryOutcome::OutcomeUnknown,
            ExchangeRecord::Failed { failure, .. } => {
                ExchangeRecoveryOutcome::Failed(ExchangeFailure::from_recorded(failure))
            }
            ExchangeRecord::Pending { claim } | ExchangeRecord::OutcomeUnknown { claim } => {
                match self.stage.staged(attempt_ref).await {
                    Ok(Some(staged)) if matches_staged_attempt(&staged, attempt_ref) => {
                        let _ = self.journal.record_staged(&claim, staged.clone()).await;
                        ExchangeRecoveryOutcome::Staged(staged)
                    }
                    Ok(Some(_)) => ExchangeRecoveryOutcome::OutcomeUnknown,
                    Ok(None) => {
                        let failure = ExchangeFailure::outcome_unknown();
                        let _ = self.journal.record_failed(&claim, failure.to_recorded()).await;
                        ExchangeRecoveryOutcome::Failed(failure)
                    }
                    Err(_) => ExchangeRecoveryOutcome::OutcomeUnknown,
                }
            }
        }
    }

    async fn existing(&self, record: ExchangeRecord) -> ExchangeOutcome {
        match record {
            ExchangeRecord::Staged { .. } => ExchangeOutcome::Failed(ExchangeFailure::denied()),
            ExchangeRecord::Failed { failure, .. } => ExchangeOutcome::Failed(ExchangeFailure::from_recorded(failure)),
            ExchangeRecord::Pending { claim } | ExchangeRecord::OutcomeUnknown { claim } => {
                let _ = self.journal.record_outcome_unknown(&claim).await;
                ExchangeOutcome::Failed(ExchangeFailure::outcome_unknown())
            }
        }
    }

    async fn fail(&self, claim: ExchangeClaim, reason: ExchangeFailureReason) -> ExchangeOutcome {
        let failure = ExchangeFailure::new(reason);
        let _ = self.journal.record_failed(&claim, failure.to_recorded()).await;
        ExchangeOutcome::Failed(failure)
    }

    async fn provider_failure(&self, claim: ExchangeClaim, error: ProviderGrantError) -> ExchangeOutcome {
        let (failure, uncertain) = match error {
            ProviderGrantError::OutcomeUnknown(_) => (ExchangeFailure::outcome_unknown(), true),
            ProviderGrantError::Unreachable(_) => {
                (ExchangeFailure::new(ExchangeFailureReason::ProviderUnreachable), false)
            }
            ProviderGrantError::Refused(ProviderRefusal::InvalidGrant) => (
                ExchangeFailure {
                    reason: ExchangeFailureReason::ProviderRejected,
                    provider_error: Some(TokenEndpointError::InvalidGrant),
                    retry_after: None,
                },
                false,
            ),
            ProviderGrantError::Refused(ProviderRefusal::ClientAuthentication) => (
                ExchangeFailure::new(ExchangeFailureReason::ClientAuthenticationRejected),
                false,
            ),
            ProviderGrantError::Refused(ProviderRefusal::RateLimited { retry_after }) => (
                ExchangeFailure {
                    reason: ExchangeFailureReason::ProviderRateLimited,
                    provider_error: None,
                    retry_after,
                },
                false,
            ),
            ProviderGrantError::Refused(ProviderRefusal::Rejected { error }) => (
                ExchangeFailure {
                    reason: ExchangeFailureReason::ProviderRejected,
                    provider_error: Some(error),
                    retry_after: None,
                },
                false,
            ),
            ProviderGrantError::Refused(ProviderRefusal::InvalidResponse) => {
                (ExchangeFailure::new(ExchangeFailureReason::ResponseInvalid), false)
            }
            ProviderGrantError::Endpoint(_)
            | ProviderGrantError::InvalidRequest(_)
            | ProviderGrantError::IntentMismatch { .. }
            | ProviderGrantError::UnsupportedMethod(_) => {
                (ExchangeFailure::new(ExchangeFailureReason::Internal), false)
            }
        };
        if uncertain {
            let _ = self.journal.record_outcome_unknown(&claim).await;
        } else {
            let _ = self.journal.record_failed(&claim, failure.to_recorded()).await;
        }
        ExchangeOutcome::Failed(failure)
    }
}

fn matches_staged_attempt(staged: &StagedAuthorizationCode, attempt_ref: &AuthorizationAttemptRef) -> bool {
    let Some(attempt_id) = attempt_ref.attempt_id.as_option() else {
        return false;
    };
    let expected = staged_secret_ref_for_attempt(attempt_id);
    staged.staged_secret_ref == expected
        && staged
            .bundle
            .secret_version_ref
            .as_option()
            .is_some_and(|version| version.version == 1 && version.secret.as_option() == Some(&expected))
}

fn capsule_scope(caller: &ExchangeCaller, admitted: &AdmittedAuthorizationCodeExchange) -> Result<CapsuleScope, ()> {
    let attempt = admitted.attempt();
    let project = attempt
        .resource_parent
        .as_option()
        .and_then(|parent| parent.project_id.as_option())
        .map(|project| project.value.clone())
        .ok_or(())?;
    let attempt_id = attempt
        .attempt_id
        .as_option()
        .map(|attempt_id| attempt_id.value.clone())
        .ok_or(())?;
    CapsuleScope::new(caller.tenant().clone(), project, attempt_id).map_err(|_| ())
}
