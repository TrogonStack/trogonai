//! The seams the service reaches outside itself through. Every port is
//! dyn-compatible and held as `Arc<dyn Port>`, so the service is generic only
//! over the event store.
//!
//! Ports that take a [`Plaintext`] or a [`CaptureHandle`] are the only places
//! those values go. Nothing here returns one.

use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{
    CardExpiry, CardRejectionReason, IdempotencyKey, ItemId, LastFour, LeaseId, Money, Origin, PostalAddress,
    PrincipalId, ProcessorChargeRef, ProcessorTokenRef, ProfileId, ProjectId, SecretRef, SecretVersion, SessionId,
    UseFailureReason, VariableName, Website,
};

use crate::plaintext::{CaptureHandle, Plaintext};

/// Why a port could not do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PortError {
    /// The dependency could not be reached or timed out; a retry may succeed.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// The dependency answered and said no; a retry will not change that.
    #[error("rejected: {0}")]
    Rejected(String),
}

/// The Secret Store. It is the only holder of a login password or an
/// environment secret value.
///
/// [`crate::secret_store::CredentialSecretStore`] backs it with the
/// `trogon-secret-store` ports (OpenBao KV v2 in production).
pub trait VaultSecretStore: Send + Sync {
    /// Writes the first version of an item's secret.
    fn write_new<'a>(
        &'a self,
        item_id: &'a ItemId,
        value: &'a Plaintext,
    ) -> BoxFuture<'a, Result<(SecretRef, SecretVersion), PortError>>;

    /// Writes a replacement for the `current` version and returns the new
    /// number. A store that versions by compare-and-set refuses when `current`
    /// is no longer the latest.
    fn write_version<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        current: SecretVersion,
        value: &'a Plaintext,
    ) -> BoxFuture<'a, Result<SecretVersion, PortError>>;

    /// Destroys every version. Destroying an unknown reference succeeds.
    fn destroy<'a>(&'a self, secret_ref: &'a SecretRef) -> BoxFuture<'a, Result<(), PortError>>;
}

/// The mutable personal data of an item: what the owner may edit and the
/// events never hold.
#[derive(Clone, PartialEq, Eq)]
pub enum Profile {
    Login {
        username: String,
        display_label: Option<String>,
    },
    PaymentCard {
        nickname: Option<String>,
        cardholder_name: Option<String>,
        billing_address: Option<String>,
    },
    Contact {
        display_label: Option<String>,
        full_name: Option<String>,
        email: Option<String>,
        phone: Option<String>,
        address: Option<PostalAddress>,
    },
}

/// Mutable personal data, keyed by the profile id an item's events carry.
pub trait ProfileStore: Send + Sync {
    fn put<'a>(&'a self, profile_id: &'a ProfileId, profile: Profile) -> BoxFuture<'a, Result<(), PortError>>;
    fn get<'a>(&'a self, profile_id: &'a ProfileId) -> BoxFuture<'a, Result<Option<Profile>, PortError>>;
    fn delete<'a>(&'a self, profile_id: &'a ProfileId) -> BoxFuture<'a, Result<(), PortError>>;
}

/// Whether a principal administers a project, so it may revoke a grant or
/// close a vault it does not own.
pub trait ProjectAdministration: Send + Sync {
    fn is_administrator<'a>(
        &'a self,
        project_id: &'a ProjectId,
        principal: &'a PrincipalId,
    ) -> BoxFuture<'a, Result<bool, PortError>>;
}

/// A card the processor tokenized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizedCard {
    pub token_ref: ProcessorTokenRef,
    pub last_four: LastFour,
    pub expiry: CardExpiry,
}

/// The processor's hosted capture: trades a handle for a token reference.
///
/// Every outward call below takes the [`IdempotencyKey`] of the work. The key
/// is derived from the item or attempt, so a call repeated after a crash
/// between the claim and the outcome carries the same key; a provider that
/// deduplicates by it does the work once.
pub trait CardCaptureProcessor: Send + Sync {
    fn tokenize<'a>(
        &'a self,
        handle: &'a CaptureHandle,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<TokenizedCard, PortError>>;
}

/// What the processor said about a tokenized card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardCheck {
    Verified,
    Rejected(CardRejectionReason),
}

/// Charges and verifies tokenized cards.
pub trait PaymentProcessor: Send + Sync {
    fn verify<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<CardCheck, PortError>>;
    fn charge<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        amount: &'a Money,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<ProcessorChargeRef, UseFailureReason>>;
    /// Drops a token whose item is destroyed. Forgetting an unknown token succeeds.
    fn forget<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<(), PortError>>;
}

/// Acts on a website for the agent without handing it the credential.
pub trait TrustedFillProcessor: Send + Sync {
    /// Signs `session_id`'s browser in to `website` with the login. The
    /// worker reads `secret_version` of `secret_ref` itself, and types once
    /// per `key` however often it is asked.
    #[allow(clippy::too_many_arguments)]
    fn sign_in<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        secret_version: SecretVersion,
        profile: &'a Profile,
        website: &'a Website,
        session_id: &'a SessionId,
        key: &'a IdempotencyKey,
        allowed_origin: Option<&'a Origin>,
    ) -> BoxFuture<'a, Result<(), UseFailureReason>>;
    /// Fills `session_id`'s page with the contact, once per `key`. The
    /// contact item names no website, so the use request names the
    /// `allowed_origin`; the worker types only on a page at that origin. It
    /// submits the form after filling only when `submit` is set.
    fn fill_contact<'a>(
        &'a self,
        profile: &'a Profile,
        allowed_origin: &'a Origin,
        submit: bool,
        session_id: &'a SessionId,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<(), UseFailureReason>>;
}

/// Binds a secret into a sandbox lease as a masked environment variable.
pub trait SandboxBindingProcessor: Send + Sync {
    fn bind<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        secret_version: SecretVersion,
        variable_name: &'a VariableName,
        session_id: &'a SessionId,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<LeaseId, UseFailureReason>>;
}
