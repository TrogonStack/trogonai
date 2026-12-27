//! Value objects: every command and event field is parsed into one of these at
//! the edge, so a decider only ever sees values that already hold their rules.

mod address;
mod card;
mod effect;
mod ids;
mod kinds;
mod names;
mod origin;
mod reasons;
mod text;

pub use address::{AddressError, CountryCode, PostalAddress, PostalAddressParts};
pub use card::{CardExpiry, CardExpiryError, Currency, Money, MoneyError};
pub use effect::{CardEffect, DispatchId, IdempotencyKey};
pub use ids::{
    AgentId, AttemptId, GrantId, ItemId, PrincipalId, ProfileId, ProjectId, SessionId, UuidIdError, VaultId,
};
pub use kinds::{ItemKind, KindError, UseKind};
pub use names::{
    CaptureRef, Label, LastFour, LastFourError, LeaseId, ProcessorChargeRef, ProcessorTokenRef, SecretRef,
    SecretVersion, SecretVersionError, UsageHint, VariableName, VariableNameError, Website, WebsiteError, Websites,
    WebsitesError,
};
pub use origin::{Origin, OriginError};
pub use reasons::{
    CardRejectionReason, CardRejectionReasonError, ReplacementFailureReason, ReplacementFailureReasonError,
    SecretWriteFailure, UseFailureReason, UseFailureReasonError, WriteAbortReason, WriteAbortReasonError,
};
pub use text::TextFieldError;

#[cfg(test)]
mod tests;
