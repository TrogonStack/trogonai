use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, SystemTime};

use buffa::MessageField;
use trogon_std::EpochClock;
use trogonai_proto::connections::types::v1alpha1::{AuditCorrelationId, ProviderAccountFingerprint};
use trogonai_proto::secrets::exchange::v1alpha1::{
    AccountIdentityFailure, AccountIdentityFailureReason, AccountIdentityReceipt, AttemptRef,
    FingerprintAccountIdentityRequest, GetAccountIdentityReceiptRequest, ResolveFailure, ResolveFailureCategory,
};

use super::authority::{
    AccountIdentityAuthority, AccountIdentityAuthorityOwner, AccountIdentityCaller, AuthorityError, AuthorizedAttempt,
};
use super::framing::{
    FingerprintBoundary, FingerprintInput, IdentityFrameError, ProviderIdentityTuple, provider_account,
};
use super::keys::{AccountIdentityKeys, KeyError};
use super::registry::{
    AccountIdentityRegistry, AccountIdentityStore, ReceiptLookup, RegistryAllocation, RegistryError,
};
use super::scope::RegistryScopeError;
use super::sealer::{AccountIdentityProbeSealer, ProbeSealError};
use super::wire::{AccountIdentityWire, AccountIdentityWireError, MAX_IDENTITY_WIRE_BYTES};

const MAX_PROBE_AGE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct AccountIdentityService<S, A, K, X, C> {
    registry: AccountIdentityRegistry<S>,
    authority: A,
    keys: K,
    sealer: X,
    clock: C,
    wire: AccountIdentityWire,
}

impl<S, A, K, X, C> AccountIdentityService<S, A, K, X, C>
where
    S: AccountIdentityStore,
    A: AccountIdentityAuthority,
    K: AccountIdentityKeys,
    X: AccountIdentityProbeSealer,
    C: EpochClock,
{
    pub fn new(store: S, authority: A, keys: K, sealer: X, clock: C) -> Result<Self, AccountIdentityServiceError> {
        Ok(Self {
            registry: AccountIdentityRegistry::new(store),
            authority,
            keys,
            sealer,
            clock,
            wire: AccountIdentityWire::new()?,
        })
    }

    pub fn registry(&self) -> &AccountIdentityRegistry<S> {
        &self.registry
    }

    pub fn wire(&self) -> &AccountIdentityWire {
        &self.wire
    }

    /// Verifies the sealed registered-worker probe and atomically allocates or
    /// replays its canonical claim/alias/receipt registry decision.
    pub async fn fingerprint(
        &self,
        caller: &AccountIdentityCaller,
        request: FingerprintAccountIdentityRequest,
    ) -> Result<AccountIdentityReceipt, AccountIdentityError> {
        let attempt = request
            .attempt_ref
            .into_option()
            .ok_or(AccountIdentityError::ProbeInvalid)?;
        let correlation_id = request
            .correlation_id
            .into_option()
            .ok_or(AccountIdentityError::ProbeInvalid)?;
        if !valid_correlation(&correlation_id) {
            return Err(AccountIdentityError::ProbeInvalid);
        }
        if request.xkey_sealed_probe.is_empty() || request.xkey_sealed_probe.len() > MAX_IDENTITY_WIRE_BYTES {
            return Err(AccountIdentityError::ProbeInvalid);
        }
        let admitted_worker = self
            .authority
            .admit_probe(caller, &attempt, &correlation_id)
            .await
            .map_err(AccountIdentityError::from)?;
        let admitted = &admitted_worker.attempt;
        let now = self.clock.system_time();
        self.verify_binding(caller, &attempt, &correlation_id, admitted, now)?;
        if !admitted.probe_supported {
            return Err(AccountIdentityError::ProbeUnsupported);
        }
        let plaintext = self
            .sealer
            .open(&request.xkey_sealed_probe, &admitted_worker.worker_xkey)
            .map_err(|_| AccountIdentityError::ProbeInvalid)?;
        if plaintext.is_empty() || plaintext.len() > MAX_IDENTITY_WIRE_BYTES {
            return Err(AccountIdentityError::ProbeInvalid);
        }
        let probe = self
            .wire
            .decode_probe(&plaintext)
            .map_err(|_| AccountIdentityError::ProbeInvalid)?;
        if probe.attempt_ref.as_option() != Some(&attempt)
            || probe.connector_definition_digest.as_option() != Some(&admitted.connector_definition_digest)
            || probe.subject_kind.as_known() != Some(admitted.subject_kind)
            || probe.correlation_id.as_option() != Some(&correlation_id)
        {
            return Err(AccountIdentityError::ProbeInvalid);
        }
        let observed_at = probe
            .observed_at
            .into_option()
            .and_then(|timestamp| SystemTime::try_from(timestamp).ok())
            .ok_or(AccountIdentityError::ProbeInvalid)?;
        if observed_at < admitted.stage_written_at
            || observed_at > now
            || now.duration_since(observed_at).map_or(true, |age| age > MAX_PROBE_AGE)
        {
            return Err(AccountIdentityError::ProbeInvalid);
        }
        let identity_input = probe.identity.as_option().ok_or(AccountIdentityError::ProbeInvalid)?;
        let identity = ProviderIdentityTuple::from_probe(identity_input).map_err(AccountIdentityError::from)?;
        admitted
            .identity_requirements
            .validate(&identity)
            .map_err(AccountIdentityError::from)?;
        let scope = admitted.registry_scope().map_err(AccountIdentityError::from)?;
        let admitted_keyring = self.keys.admitted(&scope).await.map_err(AccountIdentityError::from)?;
        let mut boundary: FingerprintBoundary = admitted.boundary.clone();
        boundary.subject_kind = admitted.subject_kind;
        let mut aliases = BTreeMap::new();
        for generation in &admitted_keyring.accepted_generations {
            let input = FingerprintInput::new(*generation, boundary.clone(), identity.clone())?;
            let alias = self
                .keys
                .alias(&scope, *generation, &input)
                .await
                .map_err(AccountIdentityError::from)?;
            aliases.insert(*generation, alias);
        }
        let write_value = aliases
            .get(&admitted_keyring.write_generation)
            .copied()
            .ok_or(AccountIdentityError::RegistryFenced)?;
        let fingerprint = ProviderAccountFingerprint {
            value: write_value.to_vec(),
            generation: admitted_keyring.write_generation,
        };
        let provider_account = provider_account(admitted.subject_kind, fingerprint, &identity)?;
        let allocation = RegistryAllocation {
            scope,
            attempt_ref: admitted.attempt_ref.clone(),
            staged_bundle_ref: admitted.staged_bundle_ref.clone(),
            correlation_id: admitted.correlation_id.clone(),
            provider_account,
            aliases,
            admitted: admitted_keyring,
            valid_until: admitted.attempt_expires_at,
            attempt_expires_at: admitted.attempt_expires_at,
            now,
        };
        self.registry
            .allocate(allocation)
            .await
            .map_err(AccountIdentityError::from)
    }

    /// Admits the registered connections service and exact attempt/stage/
    /// correlation before reading the authoritative registry. A missing
    /// receipt is `Ok(None)` only after those checks and current-epoch
    /// validation succeed.
    pub async fn account_identity_receipt(
        &self,
        caller: &AccountIdentityCaller,
        request: GetAccountIdentityReceiptRequest,
    ) -> Result<Option<AccountIdentityReceipt>, AccountIdentityError> {
        let attempt = request.attempt_ref.into_option().ok_or(AccountIdentityError::Denied)?;
        let correlation_id = request
            .correlation_id
            .into_option()
            .ok_or(AccountIdentityError::Denied)?;
        if !valid_correlation(&correlation_id) {
            return Err(AccountIdentityError::Denied);
        }
        let admitted = self
            .authority
            .admit_connections(caller, &attempt, &correlation_id)
            .await
            .map_err(AccountIdentityError::from)?;
        let now = self.clock.system_time();
        self.verify_binding(caller, &attempt, &correlation_id, &admitted, now)?;
        let scope = admitted.registry_scope().map_err(AccountIdentityError::from)?;
        let keyring = self.keys.admitted(&scope).await.map_err(AccountIdentityError::from)?;
        self.registry
            .receipt(ReceiptLookup {
                scope,
                attempt_ref: admitted.attempt_ref,
                staged_bundle_ref: admitted.staged_bundle_ref,
                correlation_id: admitted.correlation_id,
                admitted: keyring,
                attempt_expires_at: admitted.attempt_expires_at,
                now,
            })
            .await
            .map_err(AccountIdentityError::from)
    }

    fn verify_binding(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
        admitted: &AuthorizedAttempt,
        now: SystemTime,
    ) -> Result<(), AccountIdentityError> {
        let attempt_ref = attempt.attempt.as_option().ok_or(AccountIdentityError::Denied)?;
        let staged_bundle_ref = attempt
            .staged_bundle_ref
            .as_option()
            .ok_or(AccountIdentityError::Denied)?;
        if caller.tenant() != &admitted.tenant
            || attempt_ref != &admitted.attempt_ref
            || staged_bundle_ref != &admitted.staged_bundle_ref
            || staged_bundle_ref.version == 0
            || correlation_id != &admitted.correlation_id
            || admitted.attempt_expires_at <= now
            || admitted.stage_written_at > now
        {
            return Err(AccountIdentityError::Denied);
        }
        let scope = admitted.registry_scope().map_err(AccountIdentityError::from)?;
        if scope.tenant() != caller.tenant()
            || admitted.boundary.tenant != *caller.tenant()
            || admitted.boundary.custody_project_id != scope.project()
            || admitted.boundary.subject_kind != admitted.subject_kind
        {
            return Err(AccountIdentityError::IntegrityFailure);
        }
        Ok(())
    }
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

#[derive(Debug, thiserror::Error)]
pub enum AccountIdentityServiceError {
    #[error("account-identity wire validation could not be initialized: {0}")]
    Wire(#[from] AccountIdentityWireError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountIdentityError {
    Denied,
    ProbeUnsupported,
    ProbeInvalid,
    Unavailable(AccountIdentityAuthorityOwner),
    Throttled,
    KeyDenied,
    RegistryFenced,
    IntegrityFailure,
    KeyCompromised,
}

impl fmt::Display for AccountIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => f.write_str("account identity request is denied"),
            Self::ProbeUnsupported => f.write_str("the release has no supported identity probe"),
            Self::ProbeInvalid => f.write_str("account identity probe is invalid"),
            Self::Unavailable(owner) => {
                write!(f, "required authority is unavailable: {}", owner.description())
            }
            Self::Throttled => f.write_str("account identity is throttled"),
            Self::KeyDenied => f.write_str("the account-identity key is denied"),
            Self::RegistryFenced => f.write_str("the account-identity registry is fenced"),
            Self::IntegrityFailure => f.write_str("account identity failed an integrity check"),
            Self::KeyCompromised => f.write_str("the account-identity key is compromised"),
        }
    }
}

impl std::error::Error for AccountIdentityError {}

impl AccountIdentityError {
    pub const fn reason(self) -> AccountIdentityFailureReason {
        match self {
            Self::Denied => AccountIdentityFailureReason::Denied,
            Self::ProbeUnsupported => AccountIdentityFailureReason::ProbeUnsupported,
            Self::ProbeInvalid => AccountIdentityFailureReason::ProbeInvalid,
            Self::Unavailable(_) => AccountIdentityFailureReason::Unavailable,
            Self::Throttled => AccountIdentityFailureReason::Throttled,
            Self::KeyDenied => AccountIdentityFailureReason::KeyDenied,
            Self::RegistryFenced => AccountIdentityFailureReason::RegistryFenced,
            Self::IntegrityFailure => AccountIdentityFailureReason::IntegrityFailure,
            Self::KeyCompromised => AccountIdentityFailureReason::KeyCompromised,
        }
    }

    pub fn failure(self) -> AccountIdentityFailure {
        let category = match self {
            Self::Denied | Self::ProbeUnsupported | Self::ProbeInvalid => ResolveFailureCategory::Denied,
            Self::Unavailable(_) | Self::RegistryFenced => ResolveFailureCategory::Unavailable,
            Self::Throttled => ResolveFailureCategory::Throttled,
            Self::KeyDenied | Self::KeyCompromised => ResolveFailureCategory::KeyDenied,
            Self::IntegrityFailure => ResolveFailureCategory::IntegrityFailure,
        };
        AccountIdentityFailure {
            reason: self.reason().into(),
            failure: MessageField::some(ResolveFailure {
                category: category.into(),
                retry_after: MessageField::none(),
            }),
        }
    }
}

impl From<AuthorityError> for AccountIdentityError {
    fn from(error: AuthorityError) -> Self {
        match error {
            AuthorityError::Denied => Self::Denied,
            AuthorityError::ProbeUnsupported => Self::ProbeUnsupported,
            AuthorityError::Unavailable(owner) => Self::Unavailable(owner),
        }
    }
}

impl From<RegistryError> for AccountIdentityError {
    fn from(error: RegistryError) -> Self {
        match error {
            RegistryError::NotFound | RegistryError::Unavailable | RegistryError::Conflict => {
                Self::Unavailable(AccountIdentityAuthorityOwner::AccountIdentityRegistry)
            }
            RegistryError::Fenced => Self::RegistryFenced,
            RegistryError::KeyCompromised => Self::KeyCompromised,
            RegistryError::Invalid | RegistryError::Integrity | RegistryError::Exhausted => Self::IntegrityFailure,
        }
    }
}

impl From<KeyError> for AccountIdentityError {
    fn from(error: KeyError) -> Self {
        match error {
            KeyError::Unavailable => Self::Unavailable(AccountIdentityAuthorityOwner::AccountIdentityKeyring),
            KeyError::Compromised => Self::KeyCompromised,
            KeyError::Denied | KeyError::InvalidKeyRing | KeyError::MissingGeneration(_) => Self::KeyDenied,
            KeyError::DuplicateScope => Self::IntegrityFailure,
        }
    }
}

impl From<IdentityFrameError> for AccountIdentityError {
    fn from(_: IdentityFrameError) -> Self {
        Self::ProbeInvalid
    }
}

impl From<RegistryScopeError> for AccountIdentityError {
    fn from(_: RegistryScopeError) -> Self {
        Self::IntegrityFailure
    }
}

impl From<ProbeSealError> for AccountIdentityError {
    fn from(_: ProbeSealError) -> Self {
        Self::ProbeInvalid
    }
}
