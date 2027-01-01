use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use tokio::time::{Instant, timeout};
use trogon_secret_store::{SecretMaterial, SecretStoreTokenSetGet};
use trogon_std::time::EpochClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CredentialOperationId, GrantedAuthority, ProviderScope, ScopeEvidence,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CredentialRefreshRecoveryInputs, CredentialRefreshRef, CustodyOperationRef, RefreshRequestedScope,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialPurpose, RefreshRejectionReason, RefreshTrigger, TokenBundle,
};

use crate::broker::ports::{KeyPolicy, KeyPolicyDecision};
use crate::provider_grants::{
    ProviderGrantEffects, ProviderGrantError, ProviderHttp, ProviderRefusal, RefreshRequest as ProviderRefreshRequest,
    TOKEN_REQUEST_TIMEOUT,
};

use super::read::{key_policy_request, recheck, store_correlation, validate_request, validate_selected};
use super::rotation::decode_stored_token_set;
use super::{
    AuthorityWidened, BrokerMaterialError, CredentialBindingSource, CredentialLifecycleView, PreDispatchRefusal,
    PreparedTokenSetSeal, RefreshDispatch, RefreshJournal, RefreshProfile, RefreshProfileError, RefreshProfileSource,
    RefreshRejectedRecord, RefreshRejection, RefreshRequest, RefreshSettlement, RefreshTokenOmission,
    RefreshTokenSetSealer, RotationError, SelectedCredential, TokenSetOpener, TokenSetPlaintext, TokenSetRotation,
    TokenSetRotationStore, TokenSetSealBinding, TokenSetSealError,
};

/// Runs the ADR 0095 write-ahead refresh transaction.
///
/// The provider effect is unreachable until `RefreshJournal` has durably
/// appended the refresh dispatch. A successful provider response is not
/// settled until the replacement is sealed, compare-and-set written and
/// committed. Any post-I/O persistence failure stays `OutcomeUnknown`; only a
/// definitive provider refusal can become `Rejected`, and `invalid_grant` is
/// its own typed state.
pub struct RefreshCoordinator<B, S, K, O, T, J, W, P, H, C, L = NoRefreshLink> {
    bindings: B,
    store: S,
    key_policy: K,
    opener: O,
    sealer: T,
    journal: J,
    rotations: W,
    profiles: P,
    effects: ProviderGrantEffects<H>,
    clock: C,
    link: L,
}

/// Links the refresh into the custody operation before dispatch. The
/// credential stream remains the single-flight authority; this link lets the
/// custody receipt name the refresh it relied on.
pub trait RefreshDispatchLink: Send + Sync {
    fn link(
        &self,
        operation: &CustodyOperationRef,
        refresh: CredentialRefreshRef,
    ) -> impl Future<Output = Result<(), ()>> + Send;
}

/// The default no-op link for compositions that do not model a custody
/// operation stream.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRefreshLink;

impl RefreshDispatchLink for NoRefreshLink {
    async fn link(&self, _operation: &CustodyOperationRef, _refresh: CredentialRefreshRef) -> Result<(), ()> {
        Ok(())
    }
}

impl<B, S, K, O, T, J, W, P, H, C> RefreshCoordinator<B, S, K, O, T, J, W, P, H, C, NoRefreshLink> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bindings: B,
        store: S,
        key_policy: K,
        opener: O,
        sealer: T,
        journal: J,
        rotations: W,
        profiles: P,
        effects: ProviderGrantEffects<H>,
        clock: C,
    ) -> Self {
        Self {
            bindings,
            store,
            key_policy,
            opener,
            sealer,
            journal,
            rotations,
            profiles,
            effects,
            clock,
            link: NoRefreshLink,
        }
    }
}

impl<B, S, K, O, T, J, W, P, H, C, L> RefreshCoordinator<B, S, K, O, T, J, W, P, H, C, L> {
    /// Uses `link` for the custody-operation refresh link.
    pub fn with_link<N>(self, link: N) -> RefreshCoordinator<B, S, K, O, T, J, W, P, H, C, N> {
        RefreshCoordinator {
            bindings: self.bindings,
            store: self.store,
            key_policy: self.key_policy,
            opener: self.opener,
            sealer: self.sealer,
            journal: self.journal,
            rotations: self.rotations,
            profiles: self.profiles,
            effects: self.effects,
            clock: self.clock,
            link,
        }
    }
}

impl<B, S, K, O, T, J, W, P, H, C, L> RefreshCoordinator<B, S, K, O, T, J, W, P, H, C, L>
where
    B: CredentialBindingSource,
    S: SecretStoreTokenSetGet,
    K: KeyPolicy,
    O: TokenSetOpener,
    T: RefreshTokenSetSealer,
    J: RefreshJournal,
    W: TokenSetRotationStore,
    P: RefreshProfileSource,
    H: ProviderHttp,
    C: EpochClock,
    L: RefreshDispatchLink,
{
    pub async fn refresh(&self, request: RefreshRequest) -> Result<RefreshSettlement, BrokerMaterialError> {
        let material = request.material;
        validate_request(&material)?;
        // Recovery redispatch supersedes an unsettled operation and needs
        // the `RefreshRedispatch` evidence this ordinary workflow does not
        // model. Refuse it rather than append an invalid dispatch.
        if !matches!(request.trigger, RefreshTrigger::Proactive | RefreshTrigger::OnDemand) {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::InvalidProfile,
            });
        }
        let selected = self.bindings.select(&material).await?;
        if selected.lifecycle != CredentialLifecycleView::Active {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::ReconnectRequired,
            });
        }
        if selected.unsettled_refresh {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::RefreshPending,
            });
        }
        if let Err(error) = validate_selected(&material, &selected) {
            return Ok(RefreshSettlement::NotDispatched {
                reason: pre_dispatch_validation(error),
            });
        }

        let key_request = key_policy_request(&material)?;
        if let Err(error) = recheck(&self.key_policy, &key_request).await {
            return Ok(RefreshSettlement::NotDispatched {
                reason: pre_dispatch_key(error),
            });
        }

        let correlation_id = store_correlation(&material)?;
        let sealed = match self.store.get_token_set(&selected.store_ref, &correlation_id).await {
            Ok(SecretMaterial::Plaintext(value)) => value,
            Ok(SecretMaterial::Verifier(_)) => {
                return Ok(RefreshSettlement::NotDispatched {
                    reason: PreDispatchRefusal::Denied,
                });
            }
            Err(error) => {
                return Ok(RefreshSettlement::NotDispatched {
                    reason: pre_dispatch_store(error.into()),
                });
            }
        };
        if let Err(error) = recheck(&self.key_policy, &key_request).await {
            return Ok(RefreshSettlement::NotDispatched {
                reason: pre_dispatch_key(error),
            });
        }
        let Ok(encoded_envelope) = decode_stored_token_set(&sealed) else {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::MalformedMaterial,
            });
        };
        let opened = match self
            .opener
            .open(&encoded_envelope, &selected.seal_binding, &material.correlation_id)
            .await
        {
            Ok(opened) => opened,
            Err(error) => {
                return Ok(RefreshSettlement::NotDispatched {
                    reason: pre_dispatch_open(error),
                });
            }
        };
        if let Err(error) = recheck(&self.key_policy, &key_request).await {
            return Ok(RefreshSettlement::NotDispatched {
                reason: pre_dispatch_key(error),
            });
        }
        if opened.bundle_generation != material.credential_generation {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::StaleGeneration,
            });
        }
        let Some(refresh_token) = opened.refresh_token.clone() else {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::NoRefreshCredential,
            });
        };
        let now = self.clock.system_time();
        if opened
            .refresh_token_expires_at
            .is_some_and(|expires_at| expires_at <= now)
        {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::RefreshTokenExpired,
            });
        }

        if opened.earliest_refresh_at.is_some_and(|earliest| now < earliest) {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::Unavailable,
            });
        }
        let profile = match self.profiles.profile(&material, &selected).await {
            Ok(profile) => profile,
            Err(error) => {
                return Ok(RefreshSettlement::NotDispatched {
                    reason: pre_dispatch_profile(error),
                });
            }
        };
        let new_generation = match validate_profile(&selected, &profile) {
            Ok(generation) => generation,
            Err(reason) => {
                return Ok(RefreshSettlement::NotDispatched { reason });
            }
        };
        let new_seal_binding = match TokenSetSealBinding::new(
            selected.seal_binding.tenant_id.clone(),
            selected.secret_ref.clone(),
            CredentialPurpose::Live,
            new_generation,
        ) {
            Ok(binding) => binding,
            Err(_) => {
                return Ok(RefreshSettlement::NotDispatched {
                    reason: PreDispatchRefusal::IntegrityFailure,
                });
            }
        };
        let refresh_link = CredentialRefreshRef {
            resource_parent: material
                .acceptance
                .connection_ref
                .as_option()
                .map(|connection| connection.resource_parent.clone())
                .unwrap_or_default(),
            secret_ref: MessageField::some(selected.secret_ref.clone()),
            refresh_operation_id: MessageField::some(profile.operation_id.clone()),
            recovery_inputs: MessageField::some(CredentialRefreshRecoveryInputs {
                original_store_version: selected.store_ref.version().get(),
                expected_bundle_generation: selected.bundle_generation,
                fence: profile.fence,
                requested_scope: profile
                    .scope
                    .as_deref()
                    .map(|values| MessageField::some(RefreshRequestedScope { scopes: scopes(values) }))
                    .unwrap_or_default(),
                granted_authority: MessageField::some(profile.granted_authority.clone()),
            }),
        };
        if self.link.link(&material.operation, refresh_link).await.is_err() {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::Unavailable,
            });
        }
        let sealing = match self
            .sealer
            .prepare_refresh_seal(&new_seal_binding, &material.correlation_id)
            .await
        {
            Ok(sealing) => sealing,
            Err(error) => {
                let reason = match error {
                    TokenSetSealError::KeyDenied => PreDispatchRefusal::KeyDenied,
                    TokenSetSealError::Unavailable => PreDispatchRefusal::Unavailable,
                    TokenSetSealError::Internal => PreDispatchRefusal::IntegrityFailure,
                };
                return Ok(RefreshSettlement::NotDispatched { reason });
            }
        };
        if let Err(error) = recheck(&self.key_policy, &key_request).await {
            return Ok(RefreshSettlement::NotDispatched {
                reason: pre_dispatch_key(error),
            });
        }
        let deadline = sealing.deadline();
        let minimum_window = TOKEN_REQUEST_TIMEOUT * 2;
        if deadline.saturating_duration_since(Instant::now()) < minimum_window {
            return Ok(RefreshSettlement::NotDispatched {
                reason: PreDispatchRefusal::Unavailable,
            });
        }

        let dispatch = RefreshDispatch {
            secret_ref: selected.secret_ref.clone(),
            operation_id: profile.operation_id.clone(),
            expected_bundle_generation: selected.bundle_generation,
            fence: profile.fence,
            trigger: request.trigger,
            sender_expires_at: self
                .clock
                .system_time()
                .checked_add(deadline.saturating_duration_since(Instant::now()))
                .ok_or(BrokerMaterialError::Internal)?,
        };
        let durable = match self.journal.append_dispatched(dispatch.clone()).await {
            Ok(durable) => durable,
            Err(_) => {
                return Ok(RefreshSettlement::NotDispatched {
                    reason: PreDispatchRefusal::Unavailable,
                });
            }
        };
        if durable.dispatch() != &dispatch {
            return Err(BrokerMaterialError::IntegrityFailure);
        }
        let eligible = self
            .key_policy
            .recheck_refresh_sender(key_request, &durable, &selected.store_ref)
            .await;
        if !matches!(eligible, Ok(KeyPolicyDecision::Eligible))
            || deadline.saturating_duration_since(Instant::now()) < minimum_window
        {
            return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
        }

        let provider_request = ProviderRefreshRequest {
            intent: durable.into_provider_intent(),
            token_endpoint: profile.token_endpoint.clone(),
            client_authentication: profile.client_authentication.clone(),
            refresh_token,
            scope: profile.scope.clone(),
            resource: profile.resource.clone(),
            fixed_parameters: profile.fixed_parameters.clone(),
            response: profile.response.clone(),
        };

        let provider_result = timeout(TOKEN_REQUEST_TIMEOUT, self.effects.refresh(provider_request)).await;
        if Instant::now() >= deadline {
            return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
        }
        let tokens = match provider_result {
            Ok(Ok(tokens)) => tokens,
            Ok(Err(error)) => {
                return self.settle_provider_error(&selected, &profile, error).await;
            }
            Err(_) => return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await,
        };

        let authority = match granted_authority(
            &profile.granted_authority,
            profile.scope.as_deref(),
            tokens.granted_scope.as_deref(),
        ) {
            Some(authority) => authority,
            None => {
                let record = AuthorityWidened {
                    secret_ref: selected.secret_ref.clone(),
                    operation_id: profile.operation_id.clone(),
                    granted_authority: widened_authority(&profile, &tokens.granted_scope),
                };
                self.journal
                    .append_authority_widened(record)
                    .await
                    .map_err(|_| BrokerMaterialError::Unavailable)?;
                return Ok(RefreshSettlement::AuthorityWidened {
                    operation_id: profile.operation_id,
                });
            }
        };

        let (refresh_token, refresh_token_expires_at) = match (tokens.refresh_token, profile.refresh_token_omission) {
            (Some(replacement), _) => (Some(replacement), tokens.refresh_token_expires_at),
            (None, RefreshTokenOmission::KeepCurrent) => (
                opened.refresh_token,
                tokens.refresh_token_expires_at.or(opened.refresh_token_expires_at),
            ),
            (None, RefreshTokenOmission::Consumed) => (None, None),
        };
        let plaintext = TokenSetPlaintext {
            access_token: tokens.access_token,
            refresh_token,
            token_type: "Bearer".to_owned(),
            access_expiry: tokens.access_expiry.clone(),
            refresh_token_expires_at,
            earliest_refresh_at: tokens.earliest_refresh_at,
            granted_scope: tokens.granted_scope.clone(),
            issuer: profile.issuer.clone(),
            resource: profile.resource.clone(),
            bundle_generation: new_generation,
            operation_id: profile.operation_id.value.clone(),
            fence: profile.fence,
        };
        let sealed = match sealing.seal(&plaintext) {
            Ok(sealed) => sealed,
            Err(_) => {
                return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
            }
        };
        if Instant::now() >= deadline {
            return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
        }

        let rotation = TokenSetRotation {
            secret_ref: selected.secret_ref.clone(),
            expected_store_ref: selected.store_ref.clone(),
            correlation_id,
            new_generation,
            operation_id: profile.operation_id.clone(),
            fence: profile.fence,
            sealed_value: sealed,
        };
        let rotated = match self.rotations.compare_and_set(rotation).await {
            Ok(rotated) => rotated,
            Err(RotationError::Conflict | RotationError::Unavailable | RotationError::Integrity) => {
                return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
            }
        };
        if rotated.secret_version_ref.secret.as_option() != Some(&selected.secret_ref)
            || Some(rotated.secret_version_ref.version) != selected.store_ref.version().get().checked_add(1)
        {
            return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
        }
        if Instant::now() >= deadline {
            return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
        }

        let bundle = TokenBundle {
            secret_version_ref: MessageField::some(rotated.secret_version_ref.clone()),
            refresh_token_expires_at: match refresh_token_expires_at {
                Some(at) => MessageField::some(timestamp(at)?),
                None => MessageField::default(),
            },
            granted_authority: MessageField::some(authority),
            access_expiry: MessageField::some(tokens.access_expiry),
        };
        if self
            .journal
            .append_committed(
                selected.secret_ref.clone(),
                profile.operation_id.clone(),
                new_generation,
                bundle,
            )
            .await
            .is_err()
        {
            return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
        }
        Ok(RefreshSettlement::Committed {
            bundle_generation: new_generation,
            secret_version_ref: rotated.secret_version_ref,
        })
    }

    async fn settle_provider_error(
        &self,
        selected: &SelectedCredential,
        profile: &RefreshProfile,
        error: ProviderGrantError,
    ) -> Result<RefreshSettlement, BrokerMaterialError> {
        let rejection = match error {
            ProviderGrantError::Refused(ProviderRefusal::InvalidGrant) => RefreshRejection::InvalidGrant,
            ProviderGrantError::Refused(ProviderRefusal::RateLimited { retry_after }) => {
                RefreshRejection::ProviderRateLimited { retry_after }
            }
            ProviderGrantError::Unreachable(_) => RefreshRejection::ProviderUnreachable,
            ProviderGrantError::Refused(ProviderRefusal::ClientAuthentication) => {
                RefreshRejection::ClientAuthenticationRejected
            }
            ProviderGrantError::Refused(ProviderRefusal::Rejected { error }) => {
                RefreshRejection::ProviderRejected { error }
            }
            ProviderGrantError::Refused(ProviderRefusal::InvalidResponse) => RefreshRejection::ProviderRejected {
                error: trogonai_secrets_credentials_proto::v1alpha1::TokenEndpointError::Other,
            },
            ProviderGrantError::OutcomeUnknown(_) => {
                return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
            }
            // These are local construction/egress failures. They should have
            // been caught before dispatch; after dispatch the safe state is
            // uncertainty, never a fabricated provider rejection.
            ProviderGrantError::Endpoint(_)
            | ProviderGrantError::InvalidRequest(_)
            | ProviderGrantError::IntentMismatch { .. }
            | ProviderGrantError::UnsupportedMethod(_) => {
                return self.settle_unknown(&selected.secret_ref, &profile.operation_id).await;
            }
        };
        let reason = match rejection {
            RefreshRejection::InvalidGrant => RefreshRejectionReason::InvalidGrant,
            RefreshRejection::ProviderRateLimited { .. } => RefreshRejectionReason::ProviderRateLimited,
            RefreshRejection::ProviderUnreachable => RefreshRejectionReason::ProviderUnreachable,
            RefreshRejection::ClientAuthenticationRejected => RefreshRejectionReason::ClientAuthenticationRejected,
            RefreshRejection::ProviderRejected { .. } => RefreshRejectionReason::ProviderRejected,
        };
        let record = RefreshRejectedRecord {
            secret_ref: selected.secret_ref.clone(),
            operation_id: profile.operation_id.clone(),
            rejection,
        };
        self.journal
            .append_rejected(record)
            .await
            .map_err(|_| BrokerMaterialError::Unavailable)?;
        Ok(match reason {
            RefreshRejectionReason::InvalidGrant => RefreshSettlement::InvalidGrant {
                operation_id: profile.operation_id.clone(),
            },
            _ => RefreshSettlement::Rejected {
                reason,
                retry_after: match rejection {
                    RefreshRejection::ProviderRateLimited { retry_after } => retry_after,
                    _ => None,
                },
            },
        })
    }

    async fn settle_unknown(
        &self,
        secret_ref: &SecretRef,
        operation_id: &CredentialOperationId,
    ) -> Result<RefreshSettlement, BrokerMaterialError> {
        self.journal
            .append_outcome_unknown(secret_ref.clone(), operation_id.clone())
            .await
            .map_err(|_| BrokerMaterialError::Unavailable)?;
        Ok(RefreshSettlement::OutcomeUnknown {
            operation_id: operation_id.clone(),
        })
    }
}

fn validate_profile(selected: &SelectedCredential, profile: &RefreshProfile) -> Result<u64, PreDispatchRefusal> {
    if profile.operation_id.value.is_empty()
        || profile.fence <= selected.last_fence
        || profile.store_ref != selected.store_ref
        || !super::is_live_token_set_at(
            &profile.store_ref,
            &selected.secret_ref,
            selected.store_ref.version().get(),
        )
        || profile.seal_binding != selected.seal_binding
        || profile.issuer.is_empty()
        || profile.resource.as_ref().is_some_and(String::is_empty)
    {
        return Err(PreDispatchRefusal::InvalidProfile);
    }
    if let Some(scope) = &profile.scope {
        let current: std::collections::BTreeSet<&str> = profile
            .granted_authority
            .scopes
            .iter()
            .map(|scope| scope.value.as_str())
            .collect();
        if scope.is_empty()
            || scope.iter().any(|value| value.is_empty())
            || scope.iter().any(|value| !current.contains(value.as_str()))
        {
            return Err(PreDispatchRefusal::InvalidProfile);
        }
    }
    selected
        .bundle_generation
        .checked_add(1)
        .ok_or(PreDispatchRefusal::InvalidProfile)
}

pub(super) fn granted_authority(
    current: &GrantedAuthority,
    requested_scope: Option<&[String]>,
    granted_scope: Option<&[String]>,
) -> Option<GrantedAuthority> {
    let current_scopes: std::collections::BTreeSet<&str> =
        current.scopes.iter().map(|scope| scope.value.as_str()).collect();
    let (scopes, evidence) = match granted_scope {
        Some(granted) => (scopes(granted), ScopeEvidence::ProviderReported),
        None => match requested_scope {
            Some(requested) => (scopes(requested), ScopeEvidence::DocumentedOmission),
            None => return Some(current.clone()),
        },
    };
    if scopes
        .iter()
        .any(|scope| !current_scopes.contains(scope.value.as_str()))
    {
        return None;
    }
    Some(GrantedAuthority {
        scopes,
        resource_refs: current.resource_refs.clone(),
        evidence: evidence.into(),
    })
}

fn widened_authority(profile: &RefreshProfile, granted_scope: &Option<Vec<String>>) -> GrantedAuthority {
    GrantedAuthority {
        scopes: granted_scope.as_deref().map(scopes).unwrap_or_default(),
        resource_refs: profile.granted_authority.resource_refs.clone(),
        evidence: ScopeEvidence::ProviderReported.into(),
    }
}

fn scopes(values: &[String]) -> Vec<ProviderScope> {
    let unique: std::collections::BTreeSet<&str> = values.iter().map(String::as_str).collect();
    unique
        .into_iter()
        .map(|value| ProviderScope {
            value: value.to_owned(),
        })
        .collect()
}

fn pre_dispatch_key(error: BrokerMaterialError) -> PreDispatchRefusal {
    match error {
        BrokerMaterialError::KeyDenied => PreDispatchRefusal::KeyDenied,
        _ => PreDispatchRefusal::Unavailable,
    }
}

fn pre_dispatch_validation(error: BrokerMaterialError) -> PreDispatchRefusal {
    match error {
        BrokerMaterialError::Denied => PreDispatchRefusal::Denied,
        BrokerMaterialError::KeyDenied => PreDispatchRefusal::KeyDenied,
        BrokerMaterialError::Unavailable => PreDispatchRefusal::Unavailable,
        BrokerMaterialError::StaleGeneration => PreDispatchRefusal::StaleGeneration,
        BrokerMaterialError::IntegrityFailure => PreDispatchRefusal::IntegrityFailure,
        _ => PreDispatchRefusal::Denied,
    }
}

fn pre_dispatch_store(error: BrokerMaterialError) -> PreDispatchRefusal {
    match error {
        BrokerMaterialError::Denied => PreDispatchRefusal::Denied,
        _ => PreDispatchRefusal::Unavailable,
    }
}

fn pre_dispatch_open(error: super::TokenSetOpenError) -> PreDispatchRefusal {
    match error {
        super::TokenSetOpenError::KeyDenied => PreDispatchRefusal::KeyDenied,
        super::TokenSetOpenError::Unavailable => PreDispatchRefusal::Unavailable,
        super::TokenSetOpenError::Integrity => PreDispatchRefusal::IntegrityFailure,
        super::TokenSetOpenError::Malformed => PreDispatchRefusal::MalformedMaterial,
    }
}

fn pre_dispatch_profile(error: RefreshProfileError) -> PreDispatchRefusal {
    match error {
        RefreshProfileError::Denied => PreDispatchRefusal::Denied,
        RefreshProfileError::Unavailable => PreDispatchRefusal::Unavailable,
        RefreshProfileError::Invalid => PreDispatchRefusal::InvalidProfile,
    }
}

fn timestamp(time: SystemTime) -> Result<Timestamp, BrokerMaterialError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| BrokerMaterialError::IntegrityFailure)?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs()).map_err(|_| BrokerMaterialError::Internal)?,
        nanos: i32::try_from(duration.subsec_nanos()).map_err(|_| BrokerMaterialError::Internal)?,
        ..Default::default()
    })
}
