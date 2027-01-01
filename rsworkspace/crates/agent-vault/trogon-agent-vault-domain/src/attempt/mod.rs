//! The `VaultUseAttempt` stream (ADR#0119, section 7).

mod commands;
mod state;

pub use commands::{
    CardCharge, ClaimVaultUseAttempt, ClaimVaultUseAttemptError, CompleteContactFill, CompleteEnvironmentSecretBind,
    CompleteLoginSignIn, CompletePaymentCardCharge, CompleteUseError, EnvironmentBinding, RequestVaultItemUse,
    RequestVaultItemUseError, UseOutcome,
};
pub use state::{AttemptState, AttemptStatus, EvolveError, VaultUseAttemptTerminalReason, event_attempt_id, evolve};

#[cfg(test)]
mod tests;
