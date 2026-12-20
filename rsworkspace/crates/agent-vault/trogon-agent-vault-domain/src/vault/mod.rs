//! The `AgentVault` stream: open, admit, release and close (ADR#0116, sections 3 and 4).

mod commands;
mod state;

pub use commands::{
    Admission, AdmitVaultItem, AdmitVaultItemError, CloseAgentVault, CloseAgentVaultError, Closer, OpenAgentVault,
    OpenAgentVaultError, ReleaseVaultItem, ReleaseVaultItemError,
};
pub use state::{EvolveError, VaultState, evolve};

#[cfg(test)]
mod tests;
