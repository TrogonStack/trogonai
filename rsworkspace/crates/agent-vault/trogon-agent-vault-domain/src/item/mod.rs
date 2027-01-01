//! The `VaultItem` stream: reserve, write, verify, activate and destroy
//! (ADR#0119, section 5).

mod commands;
mod state;

pub use commands::{
    ActivateVaultItem, AddContact, AddEnvironmentSecret, AddItemError, AddLogin, AddPaymentCard, CardVerification,
    ClaimPaymentCardEffect, CompleteCardReplacement, CompleteVaultItemDestruction, DestroyVaultItem, DisableVaultItem,
    EnableVaultItem, ItemCommandError, RecordPaymentCardVerification, ReplacePaymentCard, ReplaceVaultItemSecret,
    ReplacementTokenization, ReplacementVerification, ReviseVaultItemHint, SecretWrite, StoreVaultItemSecret,
    Tokenization, TokenizePaymentCard, TokenizeReplacementCard, VerifyReplacementCard,
};
pub use state::{CardStage, EvolveError, ItemLifecycle, ItemState, VaultItemTerminalReason, event_item_id, evolve};

#[cfg(test)]
mod tests;
