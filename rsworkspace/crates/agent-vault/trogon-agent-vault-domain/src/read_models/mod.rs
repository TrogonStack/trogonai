//! Read models as pure folds over the streams' events. None holds a secret
//! value, a secret reference, a processor token, a PAN or a CVV: they are built
//! from state that never had them. Joining `profile_id` to mutable metadata is a
//! query concern outside this crate (event model, section 8).

mod attempts;
mod grants;
mod items;
mod names;
mod todo;

pub use attempts::{AttemptOutcome, UseDetail, VaultUseAttemptView};
pub use grants::{GrantRow, VaultUseGrantList};
pub use items::{AgentVaultSummary, ItemCounts, ItemRow, ItemTable, ReplacementStatus, VaultItemDetail, VaultItemList};
pub use names::LiveEnvironmentSecretNames;
pub use todo::{ItemWork, VaultUseTodo};

#[cfg(test)]
mod tests;

/// An event that no valid history could contain.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadModelError {
    #[error("event names no stream id")]
    MissingId,
    #[error("vault event is invalid: {0}")]
    Vault(#[from] crate::vault::EvolveError),
    #[error("item event is invalid: {0}")]
    Item(#[from] crate::item::EvolveError),
    #[error("grant event is invalid: {0}")]
    Grant(#[from] crate::grant::EvolveError),
    #[error("attempt event is invalid: {0}")]
    Attempt(#[from] crate::attempt::EvolveError),
    #[error("attempt outcome carries an unknown value")]
    UnknownValue,
    #[error("event carries an invalid object id: {0}")]
    InvalidId(#[from] crate::domain::UuidIdError),
}
