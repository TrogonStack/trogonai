//! Custody material for the native Credential Broker.
//!
//! This module connects the broker's custody boundary to the existing secret
//! store, key policy and provider effects. It has two halves:
//!
//! * [`StoredOAuthMaterial`] is the read-only [`CustodyMaterial`] implementation
//!   for a stored OAuth token set. It selects the credential from authoritative
//!   custody state, checks key policy before and after every material await,
//!   reads through [`SecretStoreTokenSetGet`](trogon_secret_store::SecretStoreTokenSetGet), opens the sealed token set
//!   behind a KSM port, and seals an exact `CredentialReply` to the registered
//!   recipient.
//! * [`RefreshCoordinator`] runs the write-ahead refresh transaction: durable
//!   refresh-specific append, one provider effect, compare-and-set rotation,
//!   and exactly one typed settlement.
//!
//! [`CustodyRefreshDispatch`] composes the coordinator with authoritative
//! credential history and its recovery journal. [`SecretStoreTokenSetRotation`]
//! adapts the secret store's versioned compare-and-set for the custody write.

mod dispatch;
mod error;
mod history;
mod key_policy;
mod oauth_binding;
mod oauth_owner_mapping;
mod ports;
mod read;
mod recipient;
mod recovery;
mod refresh;
mod refresh_profile;
mod rotation;
mod token_set;

#[cfg(test)]
mod tests;

#[cfg(feature = "connector-authority")]
pub(crate) use dispatch::OAuthRefreshManager;
pub use dispatch::{
    AdmittedOAuthMaterial, AdmittedOAuthMaterialError, ClientCredentialsDispatch, ClientCredentialsMaterial,
    CustodyRefreshDispatch, CustodyRefreshLink, LinkedCustodyRefreshDispatch, RefreshRunner,
};
pub use error::BrokerMaterialError;
pub use history::{
    AuthoritativeCredential, AuthoritativeCredentialHistory, HistoryCheckedBindings, UnsettledRefreshFacts,
};
pub use key_policy::{KeyManagementKeyPolicy, KeyPolicyError, SealingKeyRefs, StaticSealingKeyRefs};
pub use oauth_binding::{
    AuthoritativeOAuthBindings, CredentialHistoryOAuthState, OAuthCredentialState, OAuthCredentialStateSource,
    OAuthStoreRefSource, TenantBoundSecretVersion,
};
#[cfg(any(test, feature = "test-support"))]
pub use oauth_owner_mapping::InMemoryLiveTokenSetOwnerStore;
pub use oauth_owner_mapping::{
    KvLiveTokenSetOwnerStore, LiveTokenSetOwner, LiveTokenSetOwnerError, LiveTokenSetOwnerKey,
    LiveTokenSetOwnerRegistry, LiveTokenSetOwnerReservation, LiveTokenSetOwnerResolver, LiveTokenSetOwnerStore,
    LiveTokenSetOwnerStoreError,
};
pub use ports::{
    AuthorityWidened, BindingError, CredentialBindingSource, DurableRefreshDispatch, PreDispatchRefusal,
    RecipientError, RecipientKeySource, RefreshDispatch, RefreshJournal, RefreshProfile, RefreshProfileError,
    RefreshProfileSource, RefreshRejectedRecord, RefreshRejection, RefreshRequest, RefreshSettlement,
    RefreshTokenOmission, RegisteredRecipient, ReplySealer, RotatedTokenSet, RotationError, SelectedCredential,
    TokenSetRotation, TokenSetRotationStore,
};
pub use read::StoredOAuthMaterial;
#[cfg(feature = "connector-authority")]
pub(crate) use read::broker_refusal;
pub use recipient::{NkeysReplySealer, verify_recipient};
pub use recovery::{
    CandidateError, CredentialHistoryRecovery, RecoveryError, RecoveryJournal, RecoveryJournalError, RecoveryOutcome,
    RecoveryRequest, StoreTokenSetCandidate, TokenSetCandidate, TokenSetCandidateSource,
};
pub use refresh::{NoRefreshLink, RefreshCoordinator, RefreshDispatchLink};
pub use refresh_profile::{
    AuthoritativeClientCredentialsProfile, AuthoritativeRefreshProfile, ClientAuthenticationRequest,
    ClientAuthenticationSource, ClientCredentialsProfile, ClientCredentialsProfileSource,
    DiscoveredOAuthEndpointSource, DiscoveredOAuthEndpoints, PinnedDiscoveryEndpoints, RefreshAppFacts,
    RefreshAppSource, UnavailableClientAuthentication, UnavailableDiscoveredEndpoints,
};
pub use rotation::SecretStoreTokenSetRotation;
#[cfg(feature = "connector-authority")]
pub(crate) use rotation::decode_stored_token_set;
pub use token_set::{
    CredentialLifecycleView, OpenedTokenSet, PreparedTokenSetSeal, RefreshTokenSetSealer, TokenSetOpenError,
    TokenSetOpener, TokenSetPlaintext, TokenSetSealBinding, TokenSetSealError, TokenSetSealer, TokenSetValidity,
    ValidityPolicy,
};
pub(crate) use token_set::{is_live_token_set_at, is_live_token_set_for};
