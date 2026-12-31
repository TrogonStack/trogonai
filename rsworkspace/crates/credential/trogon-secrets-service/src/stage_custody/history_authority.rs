//! Production [`StageAuthority`] backed by Connector control history.
//!
//! The adapter binds the authenticated caller to the registered connections
//! service for one tenant, then reads the exact authorization attempt,
//! connection, and provider-account claim before it returns any staged
//! authority. Authorization generations come from the attempt target; live
//! bundle generations stay in custody's own credential history.

#![cfg(feature = "connector-authority")]

use std::future::Future;

use buffa::MessageField;
use trogon_connector_control::ConsentRuntime;
use trogon_connector_control::authorization_attempts::{
    AttemptStore, AuthorizationAttemptStore, AuthorizationAttemptStoreError,
};
use trogon_connector_control::provider_account_claims::{
    ProviderAccountClaimStore, ProviderAccountClaimStoreError, claim_id_for_fingerprint,
};
use trogon_connector_control::runtime::{ConnectorRuntime, RuntimeError};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, CredentialBinding, ProjectResourceParent,
    ProviderAccountClaimId, ProviderAccountFingerprint, StageDiscardTerminalOutcome, StagePromotionBinding,
    StagePromotionProtection,
};
use trogonai_connections_proto::account_claims::state::v1alpha1::ProviderAccountClaim;
use trogonai_connections_proto::account_claims::v1alpha1::ProviderAccountClaimLifecycle;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1::AuthorizationAttemptPhase;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1::{AuthorizationRecord, ConnectionLifecycle};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};

use super::ports::{
    AttemptStageFacts, CommittedActivation, StageAuthority, StageCaller, StageClaimState, StageTarget,
    StageTerminalAttempt,
};
use super::{StageError, staged_secret_ref_for_attempt};
use crate::TenantAccount;
use crate::broker_credential_history::is_valid_secret_ref;
use crate::capsule::{CapsuleRegistryError, CapsuleServiceRegistry};

/// The authoritative reads needed by [`ConnectorStageAuthority`].
///
/// Implementations must bind every read to the supplied project and fail
/// closed. The production implementation is [`ConnectorStageHistory`].
pub trait StageAuthorityHistory: Send + Sync {
    fn attempt(
        &self,
        parent: &ProjectResourceParent,
        attempt_id: &str,
    ) -> impl Future<Output = Result<(Option<AuthorizationAttempt>, Option<u64>), StageError>> + Send;

    fn connection(
        &self,
        parent: &ProjectResourceParent,
        connection_id: &str,
    ) -> impl Future<Output = Result<(Option<Connection>, Option<u64>), StageError>> + Send;

    fn claim(
        &self,
        parent: &ProjectResourceParent,
        claim_id: &ProviderAccountClaimId,
    ) -> impl Future<Output = Result<(Option<ProviderAccountClaim>, Option<u64>), StageError>> + Send;
}

/// Production reads over the connections service's protected histories.
#[derive(Clone)]
pub struct ConnectorStageHistory {
    attempts: AuthorizationAttemptStore,
    connections: ConnectorRuntime,
    claims: ProviderAccountClaimStore,
}

impl ConnectorStageHistory {
    pub fn new(
        attempts: AuthorizationAttemptStore,
        connections: ConnectorRuntime,
        claims: ProviderAccountClaimStore,
    ) -> Self {
        Self {
            attempts,
            connections,
            claims,
        }
    }
}

impl StageAuthorityHistory for ConnectorStageHistory {
    async fn attempt(
        &self,
        parent: &ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<(Option<AuthorizationAttempt>, Option<u64>), StageError> {
        self.attempts
            .load_attempt(parent, attempt_id)
            .await
            .map(|(state, revision)| (state.into_present(), revision))
            .map_err(map_attempt_error)
    }

    async fn connection(
        &self,
        parent: &ProjectResourceParent,
        connection_id: &str,
    ) -> Result<(Option<Connection>, Option<u64>), StageError> {
        self.connections
            .load_connection(parent, connection_id)
            .await
            .map(|(state, revision)| (state.into_present(), revision))
            .map_err(map_runtime_error)
    }

    async fn claim(
        &self,
        parent: &ProjectResourceParent,
        claim_id: &ProviderAccountClaimId,
    ) -> Result<(Option<ProviderAccountClaim>, Option<u64>), StageError> {
        let (state, revision) = self.claims.load(&claim_id.value).await.map_err(map_claim_error)?;
        if let Some(claim) = state.present()
            && claim.resource_parent.as_option() != Some(parent)
        {
            return Err(StageError::Denied);
        }
        Ok((state.into_present(), revision))
    }
}

/// Production [`StageAuthority`] for one tenant and custody project.
///
/// `R` resolves the tenant's registered connections service. `H` is the
/// authoritative attempt/connection/claim history. The generic parameters keep
/// contract tests on the same production path without a permissive fixture.
#[derive(Clone)]
pub struct ConnectorStageAuthority<H, R> {
    tenant: TenantAccount,
    parent: ProjectResourceParent,
    callers: R,
    history: H,
}

impl<R> ConnectorStageAuthority<ConnectorStageHistory, R> {
    pub fn new(
        attempts: AuthorizationAttemptStore,
        connections: ConnectorRuntime,
        claims: ProviderAccountClaimStore,
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        callers: R,
    ) -> Self {
        Self {
            tenant,
            parent,
            callers,
            history: ConnectorStageHistory::new(attempts, connections, claims),
        }
    }

    pub fn from_consent_runtime(
        runtime: &ConsentRuntime,
        claims: ProviderAccountClaimStore,
        tenant: TenantAccount,
        callers: R,
    ) -> Self {
        Self {
            tenant,
            parent: runtime.parent().clone(),
            callers,
            history: ConnectorStageHistory::new(runtime.attempts().clone(), runtime.connections().clone(), claims),
        }
    }
}

impl<H, R> ConnectorStageAuthority<H, R> {
    pub fn from_history(tenant: TenantAccount, parent: ProjectResourceParent, callers: R, history: H) -> Self {
        Self {
            tenant,
            parent,
            callers,
            history,
        }
    }
}

impl<H, R> ConnectorStageAuthority<H, R>
where
    H: StageAuthorityHistory,
    R: CapsuleServiceRegistry,
{
    async fn observe(&self, attempt_ref: &AuthorizationAttemptRef) -> Result<ObservedAttempt, StageError> {
        let parent = attempt_ref.resource_parent.as_option().ok_or(StageError::Denied)?;
        if parent != &self.parent {
            return Err(StageError::Denied);
        }
        let attempt_id = attempt_ref.attempt_id.as_option().ok_or(StageError::Denied)?;
        if attempt_id.value.is_empty() {
            return Err(StageError::Denied);
        }

        let (attempt_state, revision) = self.history.attempt(parent, &attempt_id.value).await?;
        let attempt = attempt_state.ok_or(StageError::Denied)?;
        let revision = revision
            .filter(|revision| *revision > 0)
            .ok_or_else(|| StageError::Refused("the authorization attempt has no stream revision".to_owned()))?;
        if attempt.attempt_id.as_option() != Some(attempt_id) || attempt.resource_parent.as_option() != Some(parent) {
            return Err(StageError::Denied);
        }
        let target = attempt
            .target
            .as_option()
            .ok_or_else(|| StageError::Refused("the authorization attempt has no target".to_owned()))?;
        if target.resource_parent.as_option() != Some(parent) {
            return Err(StageError::Denied);
        }
        validate_callback_binding(&attempt)?;

        let connection_id = target
            .connection_id
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Refused("the authorization attempt has no target connection".to_owned()))?;
        if connection_id.value.is_empty() {
            return Err(StageError::Refused(
                "the authorization target connection is empty".to_owned(),
            ));
        }
        let phase = attempt
            .phase
            .as_known()
            .ok_or_else(|| StageError::Refused("the authorization attempt phase is unknown".to_owned()))?;
        let terminal = terminal_attempt(phase, revision);

        let (connection_state, connection_revision) = self.history.connection(parent, &connection_id.value).await?;
        let connection = connection_state.ok_or(StageError::Denied)?;
        if connection_revision.unwrap_or_default() == 0 {
            return Err(StageError::Refused(
                "the target connection has no stream revision".to_owned(),
            ));
        }
        verify_connection_identity(&connection, parent, &connection_id)?;

        let target = match target.reconnect.as_option() {
            Some(reconnect) => reconnect_target(
                &connection,
                attempt_id,
                reconnect.expected_authorization_generation,
                reconnect
                    .expected_fingerprint
                    .as_option()
                    .ok_or_else(|| StageError::Refused("the reconnect target has no fingerprint".to_owned()))?,
                terminal.is_some(),
            )?,
            None => {
                verify_fresh_target(&connection, attempt_id, terminal.is_some())?;
                StageTarget::Fresh { connection_id }
            }
        };
        verify_attempt_generation(&attempt, phase, target.authorization_generation())?;

        let captured = attempt.captured.as_option();
        let captured_staged_ref = captured
            .map(|captured| captured_staged_ref(captured, parent, attempt_id))
            .transpose()?;
        let claim = match captured {
            Some(captured) if terminal.is_none() => {
                self.claim_standing(parent, attempt_id, target.connection_id(), captured)
                    .await?
            }
            _ => StageClaimState::Missing,
        };

        Ok(ObservedAttempt {
            facts: AttemptStageFacts {
                attempt_ref: AuthorizationAttemptRef {
                    attempt_id: MessageField::some(attempt_id.clone()),
                    resource_parent: MessageField::some(parent.clone()),
                },
                target,
                captured_staged_ref,
                claim,
                terminal,
            },
            attempt,
            connection,
        })
    }

    async fn claim_standing(
        &self,
        parent: &ProjectResourceParent,
        attempt_id: &AuthorizationAttemptId,
        connection_id: &ConnectionId,
        captured: &trogonai_connections_proto::authorization_attempts::v1alpha1::CapturedAuthority,
    ) -> Result<StageClaimState, StageError> {
        let account = captured
            .provider_account
            .as_option()
            .ok_or_else(|| StageError::Refused("the captured authority has no provider account".to_owned()))?;
        let fingerprint = account
            .fingerprint
            .as_option()
            .ok_or_else(|| StageError::Refused("the captured provider account has no fingerprint".to_owned()))?;
        let claim_id = claim_id_for_fingerprint(fingerprint)
            .ok_or_else(|| StageError::Refused("the captured provider fingerprint is invalid".to_owned()))?;
        let (state, revision) = self.history.claim(parent, &claim_id).await?;
        if state.is_some() && revision.unwrap_or_default() == 0 {
            return Err(StageError::Refused(
                "the provider account claim has no stream revision".to_owned(),
            ));
        }
        observe_claim(
            state.as_ref(),
            parent,
            &claim_id,
            connection_id,
            attempt_id,
            fingerprint,
        )
    }
}

impl<H, R> StageAuthority for ConnectorStageAuthority<H, R>
where
    H: StageAuthorityHistory,
    R: CapsuleServiceRegistry,
{
    async fn admit(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<AttemptStageFacts, StageError> {
        if caller.tenant() != &self.tenant {
            return Err(StageError::Denied);
        }
        let registered = self
            .callers
            .connections_service(caller.tenant())
            .await
            .map_err(map_registry_error)?;
        if registered.service() != caller.service() {
            return Err(StageError::Denied);
        }
        Ok(self.observe(attempt_ref).await?.facts)
    }

    async fn activation(
        &self,
        protection: &StagePromotionProtection,
    ) -> Result<Option<CommittedActivation>, StageError> {
        let binding = protection
            .binding
            .as_option()
            .ok_or_else(|| StageError::Invalid("the promotion protection has no binding".to_owned()))?;
        if protection.stage_stream_revision == 0 || binding.authorization_generation == 0 {
            return Err(StageError::Invalid(
                "the promotion protection has no revision or generation".to_owned(),
            ));
        }
        let attempt_ref = binding
            .attempt_ref
            .as_option()
            .ok_or_else(|| StageError::Invalid("the promotion binding has no attempt".to_owned()))?;
        let observed = self.observe(attempt_ref).await?;
        if observed.facts.terminal.is_some() {
            return Ok(None);
        }
        let phase = observed
            .attempt
            .phase
            .as_known()
            .ok_or_else(|| StageError::Refused("the authorization attempt phase is unknown".to_owned()))?;
        if !matches!(
            phase,
            AuthorizationAttemptPhase::Exchanging
                | AuthorizationAttemptPhase::OutcomeUnknown
                | AuthorizationAttemptPhase::Completed
        ) {
            return Ok(None);
        }

        let captured_staged_ref = observed
            .facts
            .captured_staged_ref
            .as_ref()
            .ok_or_else(|| StageError::Refused("the attempt has no captured staged bundle".to_owned()))?;
        let expected_binding = StagePromotionBinding {
            attempt_ref: MessageField::some(observed.facts.attempt_ref.clone()),
            staged_bundle_ref: MessageField::some(captured_staged_ref.clone()),
            connection_id: MessageField::some(observed.facts.target.connection_id().clone()),
            authorization_generation: observed.facts.target.authorization_generation(),
        };
        if binding != &expected_binding {
            return Err(StageError::Refused(
                "the protection binding is not the attempt's exact staged target".to_owned(),
            ));
        }

        let connection = &observed.connection;
        let Some(authorization) = connection.authorization.as_option() else {
            return Ok(None);
        };
        if authorization.attempt_id.as_option() != Some(&expected_binding_attempt_id(binding)?)
            || authorization.authorization_generation != binding.authorization_generation
            || authorization.stage_promotion_protection.as_option() != Some(protection)
        {
            return Ok(None);
        }
        let captured = observed
            .attempt
            .captured
            .as_option()
            .ok_or_else(|| StageError::Refused("the attempt has no captured authority".to_owned()))?;
        if authorization.provider_account != captured.provider_account {
            return Ok(None);
        }
        let claim_id = authorization
            .account_claim_id
            .as_option()
            .ok_or_else(|| StageError::Refused("the committed activation has no account claim".to_owned()))?;
        let fingerprint = captured
            .provider_account
            .as_option()
            .and_then(|account| account.fingerprint.as_option())
            .ok_or_else(|| StageError::Refused("the captured provider account has no fingerprint".to_owned()))?;
        if claim_id_for_fingerprint(fingerprint).as_ref() != Some(claim_id) {
            return Ok(None);
        }
        if observed.facts.claim != StageClaimState::Bound {
            return Ok(None);
        }
        let live_secret_ref = live_binding(authorization)?;
        Ok(Some(CommittedActivation {
            connection_id: connection_id(connection)?,
            attempt_id: expected_binding_attempt_id(binding)?,
            authorization_generation: binding.authorization_generation,
            protection: protection.clone(),
            live_secret_ref,
        }))
    }
}

struct ObservedAttempt {
    facts: AttemptStageFacts,
    attempt: AuthorizationAttempt,
    connection: Connection,
}

fn expected_binding_attempt_id(binding: &StagePromotionBinding) -> Result<AuthorizationAttemptId, StageError> {
    binding
        .attempt_ref
        .as_option()
        .and_then(|attempt| attempt.attempt_id.as_option())
        .cloned()
        .ok_or_else(|| StageError::Invalid("the promotion binding has no attempt id".to_owned()))
}

fn connection_id(connection: &Connection) -> Result<ConnectionId, StageError> {
    connection
        .id
        .as_option()
        .cloned()
        .ok_or_else(|| StageError::Refused("the committed connection has no id".to_owned()))
}

fn validate_callback_binding(attempt: &AuthorizationAttempt) -> Result<(), StageError> {
    let callback = attempt
        .callback
        .as_option()
        .ok_or_else(|| StageError::Refused("the authorization attempt has no callback binding".to_owned()))?;
    if callback.state_nonce_id.value.is_empty()
        || callback.state_signing_version.value == 0
        || callback.browser_binding_digest.value.len() != 32
        || callback.initiator_binding.key_version == 0
        || callback.initiator_binding.digest.len() != 32
    {
        return Err(StageError::Refused(
            "the authorization attempt callback binding is incomplete".to_owned(),
        ));
    }
    Ok(())
}

fn terminal_attempt(phase: AuthorizationAttemptPhase, revision: u64) -> Option<StageTerminalAttempt> {
    let outcome = match phase {
        AuthorizationAttemptPhase::Failed => StageDiscardTerminalOutcome::Failed,
        AuthorizationAttemptPhase::Expired => StageDiscardTerminalOutcome::Expired,
        AuthorizationAttemptPhase::Cancelled => StageDiscardTerminalOutcome::Cancelled,
        _ => return None,
    };
    Some(StageTerminalAttempt { revision, outcome })
}

fn captured_staged_ref(
    captured: &trogonai_connections_proto::authorization_attempts::v1alpha1::CapturedAuthority,
    parent: &ProjectResourceParent,
    attempt_id: &AuthorizationAttemptId,
) -> Result<SecretVersionRef, StageError> {
    if captured.resource_parent.as_option() != Some(parent) {
        return Err(StageError::Denied);
    }
    let staged = captured
        .staged_bundle_ref
        .as_option()
        .cloned()
        .ok_or_else(|| StageError::Refused("the captured authority has no staged bundle".to_owned()))?;
    if staged.secret.as_option() != Some(&staged_secret_ref_for_attempt(attempt_id)) || staged.version != 1 {
        return Err(StageError::Refused(
            "the captured staged bundle is not the attempt's exact stage".to_owned(),
        ));
    }
    Ok(staged)
}

fn verify_connection_identity(
    connection: &Connection,
    parent: &ProjectResourceParent,
    connection_id: &ConnectionId,
) -> Result<(), StageError> {
    if connection.id.as_option() != Some(connection_id) || connection.resource_parent.as_option() != Some(parent) {
        return Err(StageError::Denied);
    }
    Ok(())
}

fn verify_attempt_generation(
    attempt: &AuthorizationAttempt,
    phase: AuthorizationAttemptPhase,
    expected_generation: u64,
) -> Result<(), StageError> {
    if attempt.authorization_generation.is_some() && attempt.authorization_generation != Some(expected_generation) {
        return Err(StageError::Refused(
            "the attempt authorization generation differs from its target".to_owned(),
        ));
    }
    if phase == AuthorizationAttemptPhase::Completed && attempt.authorization_generation != Some(expected_generation) {
        return Err(StageError::Refused(
            "the completed attempt has no matching authorization generation".to_owned(),
        ));
    }
    Ok(())
}

fn verify_fresh_target(
    connection: &Connection,
    attempt_id: &AuthorizationAttemptId,
    terminal: bool,
) -> Result<(), StageError> {
    let lifecycle = connection
        .lifecycle
        .as_known()
        .ok_or_else(|| StageError::Refused("the target connection lifecycle is unknown".to_owned()))?;
    if lifecycle == ConnectionLifecycle::Unspecified {
        return Err(StageError::Refused(
            "the target connection lifecycle is unspecified".to_owned(),
        ));
    }
    if terminal {
        return Ok(());
    }
    if matches!(lifecycle, ConnectionLifecycle::Revoked | ConnectionLifecycle::Aborted) {
        return Err(StageError::Refused(
            "the fresh target connection is terminal".to_owned(),
        ));
    }
    match connection.authorization.as_option() {
        None => Ok(()),
        Some(authorization)
            if authorization.attempt_id.as_option() == Some(attempt_id)
                && authorization.authorization_generation == 1 =>
        {
            Ok(())
        }
        Some(_) => Err(StageError::Refused(
            "the fresh target connection belongs to another authorization".to_owned(),
        )),
    }
}

fn reconnect_target(
    connection: &Connection,
    attempt_id: &AuthorizationAttemptId,
    expected_generation: u64,
    expected_fingerprint: &ProviderAccountFingerprint,
    terminal: bool,
) -> Result<StageTarget, StageError> {
    if expected_generation == 0 {
        return Err(StageError::Refused(
            "the reconnect expected generation is zero".to_owned(),
        ));
    }
    let authorization_generation = expected_generation
        .checked_add(1)
        .ok_or_else(|| StageError::Refused("the reconnect authorization generation is exhausted".to_owned()))?;
    let authorization = connection
        .authorization
        .as_option()
        .ok_or_else(|| StageError::Refused("the reconnect connection has no authorization".to_owned()))?;
    let live_secret_ref = live_binding(authorization)?;
    if !terminal {
        let current = authorization.authorization_generation;
        if current == authorization_generation {
            if authorization.attempt_id.as_option() != Some(attempt_id) {
                return Err(StageError::Refused(
                    "the reconnect connection already advanced through another attempt".to_owned(),
                ));
            }
        } else if current != expected_generation {
            return Err(StageError::Refused(
                "the reconnect target generation is stale".to_owned(),
            ));
        }
        verify_reconnect_account(authorization, expected_fingerprint)?;
    }
    Ok(StageTarget::Reconnect {
        connection_id: connection_id(connection)?,
        live_secret_ref,
        authorization_generation,
    })
}

fn verify_reconnect_account(
    authorization: &AuthorizationRecord,
    expected_fingerprint: &ProviderAccountFingerprint,
) -> Result<(), StageError> {
    let account = authorization
        .provider_account
        .as_option()
        .ok_or_else(|| StageError::Refused("the reconnect authorization has no provider account".to_owned()))?;
    if account.fingerprint.as_option() != Some(expected_fingerprint) {
        return Err(StageError::Refused(
            "the reconnect provider account differs from the target fingerprint".to_owned(),
        ));
    }
    let claim_id = authorization
        .account_claim_id
        .as_option()
        .ok_or_else(|| StageError::Refused("the reconnect authorization has no account claim".to_owned()))?;
    if claim_id_for_fingerprint(expected_fingerprint).as_ref() != Some(claim_id) {
        return Err(StageError::Refused(
            "the reconnect account claim is not canonical".to_owned(),
        ));
    }
    Ok(())
}

fn observe_claim(
    claim: Option<&trogonai_connections_proto::account_claims::state::v1alpha1::ProviderAccountClaim>,
    parent: &ProjectResourceParent,
    claim_id: &ProviderAccountClaimId,
    connection_id: &ConnectionId,
    attempt_id: &AuthorizationAttemptId,
    fingerprint: &ProviderAccountFingerprint,
) -> Result<StageClaimState, StageError> {
    let Some(claim) = claim else {
        return Ok(StageClaimState::Missing);
    };
    if claim.claim_id.as_option() != Some(claim_id)
        || claim.resource_parent.as_option() != Some(parent)
        || claim.fingerprint.as_option() != Some(fingerprint)
    {
        return Err(StageError::Refused(
            "the provider account claim does not match the captured account".to_owned(),
        ));
    }
    let state = match claim.lifecycle.as_known() {
        Some(ProviderAccountClaimLifecycle::Held)
            if claim.holder.as_option() == Some(connection_id)
                && claim.holding_attempt_id.as_option() == Some(attempt_id) =>
        {
            StageClaimState::Held
        }
        Some(ProviderAccountClaimLifecycle::Bound)
            if claim.holder.as_option() == Some(connection_id) && claim.holding_attempt_id.as_option().is_none() =>
        {
            StageClaimState::Bound
        }
        Some(
            ProviderAccountClaimLifecycle::Held
            | ProviderAccountClaimLifecycle::Bound
            | ProviderAccountClaimLifecycle::Released,
        ) => StageClaimState::Missing,
        _ => {
            return Err(StageError::Refused(
                "the provider account claim lifecycle is unknown".to_owned(),
            ));
        }
    };
    Ok(state)
}

fn live_binding(authorization: &AuthorizationRecord) -> Result<SecretRef, StageError> {
    let first = authorization
        .bindings
        .first()
        .ok_or_else(|| StageError::Refused("the committed authorization has no credential binding".to_owned()))?;
    validate_binding(first)?;
    let live_secret_ref = first
        .secret_ref
        .as_option()
        .cloned()
        .ok_or_else(|| StageError::Refused("the committed authorization has no live SecretRef".to_owned()))?;
    if authorization
        .bindings
        .iter()
        .any(|binding| binding.secret_ref.as_option() != Some(&live_secret_ref))
    {
        return Err(StageError::Refused(
            "the committed authorization names more than one live token set".to_owned(),
        ));
    }
    for binding in &authorization.bindings {
        validate_binding(binding)?;
    }
    Ok(live_secret_ref)
}

fn validate_binding(binding: &CredentialBinding) -> Result<(), StageError> {
    if binding.role.as_option().is_none()
        || binding.binding_generation == 0
        || binding.borrowed
        || binding
            .secret_ref
            .as_option()
            .is_none_or(|secret_ref| !is_valid_secret_ref(secret_ref))
    {
        return Err(StageError::Refused(
            "the committed authorization has an invalid live credential binding".to_owned(),
        ));
    }
    Ok(())
}

fn map_attempt_error(error: AuthorizationAttemptStoreError) -> StageError {
    match error {
        AuthorizationAttemptStoreError::IdentityMismatch | AuthorizationAttemptStoreError::InvalidStreamId(_) => {
            StageError::Denied
        }
        _ => StageError::Unavailable(error.to_string()),
    }
}

fn map_claim_error(error: ProviderAccountClaimStoreError) -> StageError {
    match error {
        ProviderAccountClaimStoreError::IdentityMismatch | ProviderAccountClaimStoreError::InvalidStreamId(_) => {
            StageError::Denied
        }
        _ => StageError::Unavailable(error.to_string()),
    }
}

fn map_runtime_error(error: RuntimeError) -> StageError {
    match error {
        RuntimeError::StreamIdentityMismatch | RuntimeError::Revision(_) => StageError::Denied,
        _ => StageError::Unavailable(error.to_string()),
    }
}

fn map_registry_error(error: CapsuleRegistryError) -> StageError {
    match error {
        CapsuleRegistryError::NotFound => StageError::Denied,
        CapsuleRegistryError::Unavailable => {
            StageError::Unavailable("the connections service registry is unavailable".to_owned())
        }
    }
}

#[cfg(test)]
mod tests;
