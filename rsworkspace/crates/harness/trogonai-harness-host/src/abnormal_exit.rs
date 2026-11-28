//! Restoring the terminal when the runtime is stopped by SIGTERM or SIGHUP.

use crate::{OperatingSystem, Target};

/// Why abnormal-exit handlers could not be installed or removed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AbnormalExitError {
    /// This host does not install abnormal-exit handlers.
    #[error("this host does not install abnormal-exit handlers")]
    Unsupported,
    /// Installing or removing the handlers failed.
    #[error("abnormal-exit handlers could not be changed: {0}")]
    Failed(String),
}

/// Installs and removes handlers that restore the terminal on SIGTERM/SIGHUP.
pub trait AbnormalExitHandlers {
    /// Registers handlers that write `restore` before the process dies.
    ///
    /// # Errors
    ///
    /// Returns [`AbnormalExitError::Unsupported`] on hosts with no handlers
    /// to install, and [`AbnormalExitError::Failed`] when registration fails.
    fn install(&mut self, restore: &'static str) -> Result<(), AbnormalExitError>;

    /// Removes handlers installed by [`Self::install`].
    ///
    /// # Errors
    ///
    /// Returns [`AbnormalExitError::Failed`] when removal fails.
    fn uninstall(&mut self) -> Result<(), AbnormalExitError>;
}

/// A host with no abnormal-exit handlers to install.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAbnormalExitHandlers;

impl AbnormalExitHandlers for NoAbnormalExitHandlers {
    fn install(&mut self, _restore: &'static str) -> Result<(), AbnormalExitError> {
        Err(AbnormalExitError::Unsupported)
    }

    fn uninstall(&mut self) -> Result<(), AbnormalExitError> {
        Ok(())
    }
}

/// Whether abnormal-exit handlers and job control are meaningful on `target`.
#[must_use]
pub const fn supports_terminal_job_control(target: Target) -> bool {
    match target {
        Target::Wasm(_) => false,
        Target::Native(os) => matches!(
            os,
            OperatingSystem::MacOs | OperatingSystem::Linux | OperatingSystem::Other
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_handlers_says_so() {
        assert!(matches!(
            NoAbnormalExitHandlers.install("").err(),
            Some(AbnormalExitError::Unsupported)
        ));
    }

    #[test]
    fn wasm_and_windows_targets_do_not_offer_job_control() {
        assert!(!supports_terminal_job_control(Target::Wasm(OperatingSystem::Linux)));
        assert!(!supports_terminal_job_control(Target::Native(OperatingSystem::Windows)));
    }
}
