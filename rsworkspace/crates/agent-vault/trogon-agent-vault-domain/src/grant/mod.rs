//! The `VaultUseGrant` stream (ADR#0119, section 6).

mod commands;
mod state;

pub use commands::{GrantVaultUse, GrantVaultUseError, RevokeVaultUseGrant, RevokeVaultUseGrantError};
pub use state::{EvolveError, GrantState, event_grant_id, evolve};

#[cfg(test)]
mod tests;
