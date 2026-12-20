//! The `VaultItem` stream: reserve, write, verify, activate and destroy
//! (ADR#0116, section 5).

mod commands;
mod state;

pub use commands::{
    ActivateVaultItem, AddContact, AddEnvironmentSecret, AddItemError, AddLogin, AddPaymentCard, CardVerification,
    ClaimPaymentCardEffect, CompleteVaultItemDestruction, DestroyVaultItem, DisableVaultItem, EnableVaultItem,
    ItemCommandError, RecordPaymentCardVerification, ReplaceVaultItemSecret, ReviseVaultItemHint, SecretWrite,
    StoreVaultItemSecret, Tokenization, TokenizePaymentCard,
};
pub use state::{CardStage, EvolveError, ItemLifecycle, ItemState, event_item_id, evolve};

#[cfg(test)]
mod tests;
