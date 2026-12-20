//! The seams the service reaches outside itself through. Every port is
//! dyn-compatible and held as `Arc<dyn Port>`, so the service is generic only
//! over the event store.
//!
//! Ports that take a [`Plaintext`] or a [`CaptureHandle`] are the only places
//! those values go. Nothing here returns one.

use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{
    AttemptId, CardExpiry, CardRejectionReason, ItemId, LastFour, LeaseId, Money, PrincipalId, ProcessorChargeRef,
    ProcessorTokenRef, ProfileId, ProjectId, SecretRef, SecretVersion, SessionId, UseFailureReason, VariableName,
    Website,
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
/// The existing `trogon-secrets-client` is a release-side client: it resolves a
/// token to a value for a sandbox and has no write, replace or destroy, so it
/// cannot back this port. A production adapter is a separate piece of work.
pub trait VaultSecretStore: Send + Sync {
    /// Writes the first version of an item's secret.
    fn write_new<'a>(
        &'a self,
        item_id: &'a ItemId,
        value: &'a Plaintext,
    ) -> BoxFuture<'a, Result<(SecretRef, SecretVersion), PortError>>;

    /// Writes a replacement version and returns its number.
    fn write_version<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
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
        address: Option<String>,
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

/// Request data that is neither an event nor personal data and must survive
/// between the request and an asynchronous processor: the card capture handle
/// and the amount of a charge. Neither is secret; both are single-use.
pub trait IntentStore: Send + Sync {
    fn put_capture<'a>(&'a self, item_id: &'a ItemId, handle: CaptureHandle) -> BoxFuture<'a, Result<(), PortError>>;
    fn capture<'a>(&'a self, item_id: &'a ItemId) -> BoxFuture<'a, Result<Option<CaptureHandle>, PortError>>;
    fn forget_capture<'a>(&'a self, item_id: &'a ItemId) -> BoxFuture<'a, Result<(), PortError>>;
    fn put_charge<'a>(&'a self, attempt_id: &'a AttemptId, amount: Money) -> BoxFuture<'a, Result<(), PortError>>;
    fn charge<'a>(&'a self, attempt_id: &'a AttemptId) -> BoxFuture<'a, Result<Option<Money>, PortError>>;
}

/// A card the processor tokenized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizedCard {
    pub token_ref: ProcessorTokenRef,
    pub last_four: LastFour,
    pub expiry: CardExpiry,
}

/// The processor's hosted capture: trades a handle for a token reference.
pub trait CardCaptureProcessor: Send + Sync {
    fn tokenize<'a>(&'a self, handle: &'a CaptureHandle) -> BoxFuture<'a, Result<TokenizedCard, PortError>>;
}

/// What the processor said about a tokenized card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardCheck {
    Verified,
    Rejected(CardRejectionReason),
}

/// Charges and verifies tokenized cards.
pub trait PaymentProcessor: Send + Sync {
    fn verify<'a>(&'a self, token: &'a ProcessorTokenRef) -> BoxFuture<'a, Result<CardCheck, PortError>>;
    fn charge<'a>(
        &'a self,
        token: &'a ProcessorTokenRef,
        amount: &'a Money,
    ) -> BoxFuture<'a, Result<ProcessorChargeRef, UseFailureReason>>;
    /// Drops a token whose item is destroyed. Forgetting an unknown token succeeds.
    fn forget<'a>(&'a self, token: &'a ProcessorTokenRef) -> BoxFuture<'a, Result<(), PortError>>;
}

/// Acts on a website for the agent without handing it the credential.
pub trait TrustedFillProcessor: Send + Sync {
    fn sign_in<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        profile: &'a Profile,
        website: &'a Website,
    ) -> BoxFuture<'a, Result<(), UseFailureReason>>;
    fn fill_contact<'a>(&'a self, profile: &'a Profile) -> BoxFuture<'a, Result<(), UseFailureReason>>;
}

/// Binds a secret into a sandbox lease as a masked environment variable.
pub trait SandboxBindingProcessor: Send + Sync {
    fn bind<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        variable_name: &'a VariableName,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<LeaseId, UseFailureReason>>;
}
