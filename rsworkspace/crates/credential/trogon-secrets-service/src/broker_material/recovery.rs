//! Settlement of an uncertain refresh without a second provider effect.
//!
//! A refresh that reached `CredentialRefreshOutcomeUnknown` is never
//! redispatched here. Recovery first looks for the exact durable candidate:
//! the successor store version sealed for this operation id and fence. If it
//! exists, recovery appends the matching `CredentialRefreshCommitted`. A
//! candidate whose grant is wider than the committed authority invalidates
//! with `AUTHORITY_WIDENED`. If no attributable candidate exists, the
//! credential becomes `REFRESH_OUTCOME_LOST`. Both invalidation paths leave
//! the provider grant as cleanup debt. Neither path calls the provider.

use std::error::Error;
use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_credential_domain::CredentialVersion;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_secret_store::{SecretMaterial, SecretStoreTokenSetGet, TokenSetRef, TokenSetStoreError};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, CredentialOperationId, GrantedAuthority, ProviderScope, ScopeEvidence,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::TokenBundle;

use crate::broker_credential_history::CredentialHistoryStore;

use super::refresh::granted_authority;
use super::rotation::decode_stored_token_set;
use super::{
    AuthorityWidened, TokenSetOpenError, TokenSetOpener, TokenSetSealBinding, UnsettledRefreshFacts,
    is_live_token_set_for,
};

/// The durable candidate a recovery pass may attribute to its operation.
#[derive(Clone, Debug, PartialEq)]
pub struct TokenSetCandidate {
    pub secret_version_ref: SecretVersionRef,
    pub access_expiry: AccessExpiry,
    pub refresh_token_expires_at: Option<SystemTime>,
    pub granted_scope: Option<Vec<String>>,
}

/// Reads the exact successor candidate for an uncertain refresh.
pub trait TokenSetCandidateSource: Send + Sync {
    /// Error raised when the candidate cannot be read or opened.
    type Error: Error + Send + Sync + 'static;

    /// Returns a candidate only when it is sealed at the expected successor
    /// generation and carries the exact operation id and fence.
    fn candidate(
        &self,
        request: &RecoveryRequest,
    ) -> impl Future<Output = Result<Option<TokenSetCandidate>, Self::Error>> + Send;
}

impl<S: TokenSetCandidateSource + ?Sized> TokenSetCandidateSource for &S {
    type Error = S::Error;

    async fn candidate(&self, request: &RecoveryRequest) -> Result<Option<TokenSetCandidate>, Self::Error> {
        S::candidate(*self, request).await
    }
}

/// Reads the successor token-set version and opens it at the expected
/// generation. A missing version or an envelope sealed for another
/// generation/operation/fence is not a candidate.
pub struct StoreTokenSetCandidate<S, O> {
    store: S,
    opener: O,
}

impl<S, O> StoreTokenSetCandidate<S, O> {
    /// Reads candidates through the correlated store and the token-set opener.
    pub fn new(store: S, opener: O) -> Self {
        Self { store, opener }
    }
}

impl<S, O> TokenSetCandidateSource for StoreTokenSetCandidate<S, O>
where
    S: SecretStoreTokenSetGet,
    O: TokenSetOpener,
{
    type Error = CandidateError;

    async fn candidate(&self, request: &RecoveryRequest) -> Result<Option<TokenSetCandidate>, Self::Error> {
        let expected_generation = request
            .expected_bundle_generation
            .checked_add(1)
            .ok_or(CandidateError::InvalidRequest)?;
        if request.seal_binding.bundle_generation != expected_generation
            || request.seal_binding.secret_ref != request.secret_ref
        {
            return Err(CandidateError::InvalidRequest);
        }
        if !is_live_token_set_for(&request.store_ref, &request.secret_ref) {
            return Err(CandidateError::InvalidRequest);
        }
        let successor_version = request
            .store_ref
            .version()
            .get()
            .checked_add(1)
            .and_then(|version| CredentialVersion::new(version).ok())
            .ok_or(CandidateError::InvalidRequest)?;
        let successor = TokenSetRef::new(request.store_ref.locator().clone(), successor_version);
        let correlation_id = trogon_credential_domain::AuditCorrelationId::new(&request.correlation_id.value)
            .map_err(|_| CandidateError::InvalidRequest)?;
        let material = match self.store.get_token_set(&successor, &correlation_id).await {
            Ok(SecretMaterial::Plaintext(value)) => value,
            Ok(SecretMaterial::Verifier(_)) => return Ok(None),
            Err(TokenSetStoreError::Missing { .. } | TokenSetStoreError::VersionMissing { .. }) => return Ok(None),
            Err(_) => return Err(CandidateError::Unavailable),
        };
        let Ok(sealed) = decode_stored_token_set(&material) else {
            return Ok(None);
        };
        let opened = match self
            .opener
            .open(&sealed, &request.seal_binding, &request.correlation_id)
            .await
        {
            Ok(opened) => opened,
            Err(TokenSetOpenError::Integrity | TokenSetOpenError::Malformed) => return Ok(None),
            Err(TokenSetOpenError::KeyDenied) => return Err(CandidateError::KeyDenied),
            Err(TokenSetOpenError::Unavailable) => return Err(CandidateError::Unavailable),
        };
        if opened.bundle_generation != request.seal_binding.bundle_generation
            || opened.operation_id != request.operation_id.value
            || opened.fence != request.fence
        {
            return Ok(None);
        }
        Ok(Some(TokenSetCandidate {
            secret_version_ref: SecretVersionRef {
                secret: MessageField::some(request.secret_ref.clone()),
                version: successor_version.get(),
            },
            access_expiry: opened.access_expiry,
            refresh_token_expires_at: opened.refresh_token_expires_at,
            granted_scope: opened.granted_scope,
        }))
    }
}

/// Why the candidate could not be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CandidateError {
    #[error("the recovery request is invalid")]
    InvalidRequest,
    #[error("the tenant key refused the candidate read")]
    KeyDenied,
    #[error("the candidate store is unavailable")]
    Unavailable,
}

/// One uncertain refresh to settle.
#[derive(Clone, Debug, PartialEq)]
pub struct RecoveryRequest {
    pub secret_ref: SecretRef,
    pub operation_id: CredentialOperationId,
    pub expected_bundle_generation: u64,
    pub fence: u64,
    /// The scope sent by the dispatch, resolved from the same pinned profile.
    pub requested_scope: Option<Vec<String>>,
    /// The live token-set version the dispatch read. The candidate must be its
    /// exact successor on the same locator.
    pub store_ref: TokenSetRef,
    /// The sealing binding for the expected successor generation.
    pub seal_binding: TokenSetSealBinding,
    pub correlation_id: AuditCorrelationId,
}

/// The durable result of a recovery pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryOutcome {
    Committed { bundle_generation: u64 },
    ReconnectRequired,
    NotUnsettled,
}

/// Why recovery could not settle the operation.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RecoveryError {
    #[error("the recovery request is invalid")]
    InvalidRequest,
    #[error("the credential history is unavailable: {0}")]
    History(String),
    #[error("the durable candidate could not be read: {0}")]
    Candidate(String),
    #[error("the recovery settlement could not be appended: {0}")]
    Journal(String),
}

/// The durable journal operations recovery needs.
pub trait RecoveryJournal: Send + Sync {
    /// Error raised when the journal cannot answer.
    type Error: Error + Send + Sync + 'static;

    /// Returns the current unsettled refresh, if any.
    fn load_unsettled(
        &self,
        secret_ref: &SecretRef,
    ) -> impl Future<Output = Result<Option<UnsettledRefreshFacts>, Self::Error>> + Send;

    /// Returns a terminal outcome only for the exact settled dispatch.
    fn load_terminal(
        &self,
        _request: &RecoveryRequest,
    ) -> impl Future<Output = Result<Option<RecoveryOutcome>, Self::Error>> + Send {
        async { Ok(None) }
    }

    /// Appends the committed settlement for an attributable candidate.
    fn commit_recovered(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        bundle_generation: u64,
        bundle: TokenBundle,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Records `REFRESH_OUTCOME_LOST` and the provider-revoke cleanup debt.
    fn record_outcome_lost(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        expected_bundle_generation: u64,
        fence: u64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Records the exact operation/generation as unknown after its durable
    /// sender expiry. The Decider rejects this before expiry.
    fn record_expired_outcome_unknown(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        expected_bundle_generation: u64,
        fence: u64,
        observed_at: SystemTime,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Records `AUTHORITY_WIDENED` and the provider-revoke cleanup debt for a
    /// durable candidate whose grant is wider than the committed authority.
    fn record_authority_widened(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        granted_authority: GrantedAuthority,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

impl<S> RecoveryJournal for CredentialHistoryStore<S>
where
    S: StreamRead<str> + StreamAppend<str> + Send + Sync + 'static,
{
    type Error = RecoveryJournalError;

    async fn load_unsettled(&self, secret_ref: &SecretRef) -> Result<Option<UnsettledRefreshFacts>, Self::Error> {
        let snapshot = CredentialHistoryStore::load(self, secret_ref)
            .await
            .map_err(|error| RecoveryJournalError::History(error.to_string()))?;
        let Some(credential) = snapshot.present() else {
            return Ok(None);
        };
        Ok(credential
            .unsettled_refresh
            .as_option()
            .map(|unsettled| UnsettledRefreshFacts {
                operation_id: unsettled
                    .operation_id
                    .as_option()
                    .map(|operation| operation.value.clone())
                    .unwrap_or_default(),
                expected_bundle_generation: unsettled.expected_bundle_generation,
                fence: unsettled.fence,
                outcome_unknown: unsettled.outcome_unknown,
                sender_expires_at: unsettled
                    .sender_expires_at
                    .as_option()
                    .and_then(super::history::system_time),
            }))
    }

    async fn load_terminal(&self, request: &RecoveryRequest) -> Result<Option<RecoveryOutcome>, Self::Error> {
        self.load_refresh_recovery_outcome(
            &request.secret_ref,
            &request.operation_id,
            request.expected_bundle_generation,
            request.fence,
        )
        .await
        .map_err(|error| RecoveryJournalError::History(error.to_string()))
    }

    async fn commit_recovered(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        bundle_generation: u64,
        bundle: TokenBundle,
    ) -> Result<(), Self::Error> {
        self.append_committed_inner(secret_ref, operation_id, bundle_generation, bundle, true)
            .await
            .map_err(|error| RecoveryJournalError::Append(error.to_string()))
    }

    async fn record_outcome_lost(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        expected_bundle_generation: u64,
        fence: u64,
    ) -> Result<(), Self::Error> {
        self.append_refresh_outcome_lost(secret_ref, operation_id, expected_bundle_generation, fence)
            .await
            .map_err(|error| RecoveryJournalError::Append(error.to_string()))
    }

    async fn record_expired_outcome_unknown(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        expected_bundle_generation: u64,
        fence: u64,
        observed_at: SystemTime,
    ) -> Result<(), Self::Error> {
        self.append_outcome_unknown_inner(
            secret_ref,
            operation_id,
            Some((expected_bundle_generation, fence)),
            Some(observed_at),
        )
        .await
        .map_err(|error| RecoveryJournalError::Append(error.to_string()))
    }

    async fn record_authority_widened(
        &self,
        secret_ref: SecretRef,
        operation_id: CredentialOperationId,
        granted_authority: GrantedAuthority,
    ) -> Result<(), Self::Error> {
        super::RefreshJournal::append_authority_widened(
            self,
            AuthorityWidened {
                secret_ref,
                operation_id,
                granted_authority,
            },
        )
        .await
        .map_err(|error| RecoveryJournalError::Append(error.to_string()))
    }
}

/// Why the recovery journal could not answer.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RecoveryJournalError {
    #[error("the credential history is unavailable: {0}")]
    History(String),
    #[error("the recovery settlement could not be appended: {0}")]
    Append(String),
}

/// Settles uncertain refreshes from durable custody evidence only.
pub struct CredentialHistoryRecovery<J, C> {
    journal: J,
    candidates: C,
}

impl<J, C> CredentialHistoryRecovery<J, C> {
    /// Uses the authoritative journal and the durable candidate source.
    pub fn new(journal: J, candidates: C) -> Self {
        Self { journal, candidates }
    }
}

impl<J, C> CredentialHistoryRecovery<J, C>
where
    J: RecoveryJournal,
    C: TokenSetCandidateSource,
{
    /// Settles an unsettled refresh from its exact durable successor, even if
    /// the sender died before recording `OutcomeUnknown`. It never dispatches.
    ///
    /// Without a successor, the sender's durable expiry must first pass. The
    /// exact operation/generation is then recorded unknown before the
    /// credential is invalidated, so a late sender cannot settle it.
    pub async fn recover(
        &self,
        request: RecoveryRequest,
        authority: GrantedAuthority,
    ) -> Result<RecoveryOutcome, RecoveryError> {
        self.recover_at(request, authority, SystemTime::now()).await
    }

    /// Recovery with an explicit observation time, for deterministic callers
    /// and tests. The journal still enforces the persisted sender expiry.
    pub async fn recover_at(
        &self,
        request: RecoveryRequest,
        authority: GrantedAuthority,
        observed_at: SystemTime,
    ) -> Result<RecoveryOutcome, RecoveryError> {
        if request.seal_binding.bundle_generation
            != request
                .expected_bundle_generation
                .checked_add(1)
                .ok_or(RecoveryError::InvalidRequest)?
            || request.seal_binding.secret_ref != request.secret_ref
            || request.store_ref.version().get() == 0
            || !is_live_token_set_for(&request.store_ref, &request.secret_ref)
        {
            return Err(RecoveryError::InvalidRequest);
        }
        let Some(unsettled) = self
            .journal
            .load_unsettled(&request.secret_ref)
            .await
            .map_err(|error| RecoveryError::History(error.to_string()))?
        else {
            return self
                .journal
                .load_terminal(&request)
                .await
                .map(|outcome| outcome.unwrap_or(RecoveryOutcome::NotUnsettled))
                .map_err(|error| RecoveryError::History(error.to_string()));
        };
        if unsettled.operation_id != request.operation_id.value
            || unsettled.expected_bundle_generation != request.expected_bundle_generation
            || unsettled.fence != request.fence
        {
            return Ok(RecoveryOutcome::NotUnsettled);
        }

        let candidate = self
            .candidates
            .candidate(&request)
            .await
            .map_err(|error| RecoveryError::Candidate(error.to_string()))?;
        if let Some(candidate) = candidate {
            return self.settle_candidate(request, authority, candidate).await;
        }
        if !unsettled.outcome_unknown {
            let Some(sender_expires_at) = unsettled.sender_expires_at else {
                // A legacy dispatch has no authoritative expiry. Only the
                // sender's own OutcomeUnknown may release it.
                return Ok(RecoveryOutcome::NotUnsettled);
            };
            if observed_at < sender_expires_at {
                return Ok(RecoveryOutcome::NotUnsettled);
            }
            if let Err(error) = self
                .journal
                .record_expired_outcome_unknown(
                    request.secret_ref.clone(),
                    request.operation_id.clone(),
                    request.expected_bundle_generation,
                    request.fence,
                    observed_at,
                )
                .await
            {
                return self.after_journal_error(&request, error).await;
            }
            if let Some(candidate) = self
                .candidates
                .candidate(&request)
                .await
                .map_err(|error| RecoveryError::Candidate(error.to_string()))?
            {
                return self.settle_candidate(request, authority, candidate).await;
            }
        }
        match self
            .journal
            .record_outcome_lost(
                request.secret_ref.clone(),
                request.operation_id.clone(),
                request.expected_bundle_generation,
                request.fence,
            )
            .await
        {
            Ok(()) => Ok(RecoveryOutcome::ReconnectRequired),
            Err(error) => self.after_journal_error(&request, error).await,
        }
    }

    async fn settle_candidate(
        &self,
        request: RecoveryRequest,
        authority: GrantedAuthority,
        candidate: TokenSetCandidate,
    ) -> Result<RecoveryOutcome, RecoveryError> {
        let Some(granted) = granted_authority(
            &authority,
            request.requested_scope.as_deref(),
            candidate.granted_scope.as_deref(),
        ) else {
            let widened = widened_authority(&authority, &candidate.granted_scope);
            if let Err(error) = self
                .journal
                .record_authority_widened(request.secret_ref.clone(), request.operation_id.clone(), widened)
                .await
            {
                return self.after_journal_error(&request, error).await;
            }
            return Ok(RecoveryOutcome::ReconnectRequired);
        };

        let bundle_generation = request
            .expected_bundle_generation
            .checked_add(1)
            .ok_or(RecoveryError::InvalidRequest)?;
        let bundle = TokenBundle {
            secret_version_ref: MessageField::some(candidate.secret_version_ref),
            refresh_token_expires_at: match candidate.refresh_token_expires_at {
                Some(at) => MessageField::some(timestamp(at)?),
                None => MessageField::default(),
            },
            granted_authority: MessageField::some(granted),
            access_expiry: MessageField::some(candidate.access_expiry),
        };
        if let Err(error) = self
            .journal
            .commit_recovered(
                request.secret_ref.clone(),
                request.operation_id.clone(),
                bundle_generation,
                bundle,
            )
            .await
        {
            return self.after_journal_error(&request, error).await;
        }
        Ok(RecoveryOutcome::Committed { bundle_generation })
    }

    async fn after_journal_error(
        &self,
        request: &RecoveryRequest,
        error: impl std::fmt::Display,
    ) -> Result<RecoveryOutcome, RecoveryError> {
        match self.journal.load_terminal(request).await {
            Ok(Some(outcome)) => Ok(outcome),
            _ => Err(RecoveryError::Journal(error.to_string())),
        }
    }
}

fn widened_authority(current: &GrantedAuthority, granted_scope: &Option<Vec<String>>) -> GrantedAuthority {
    let scopes = granted_scope
        .as_deref()
        .map(|values| {
            let unique: std::collections::BTreeSet<&str> = values.iter().map(String::as_str).collect();
            unique
                .into_iter()
                .map(|value| ProviderScope {
                    value: value.to_owned(),
                })
                .collect()
        })
        .unwrap_or_default();
    GrantedAuthority {
        scopes,
        resource_refs: current.resource_refs.clone(),
        evidence: ScopeEvidence::ProviderReported.into(),
    }
}

fn timestamp(time: SystemTime) -> Result<Timestamp, RecoveryError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| RecoveryError::InvalidRequest)?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs()).map_err(|_| RecoveryError::InvalidRequest)?,
        nanos: i32::try_from(duration.subsec_nanos()).map_err(|_| RecoveryError::InvalidRequest)?,
        ..Default::default()
    })
}
