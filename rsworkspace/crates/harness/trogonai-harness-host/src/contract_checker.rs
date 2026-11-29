//! Deciding whether a task contract holds.
//!
//! Evaluating a contract reads protected files and runs programs, so the agent
//! asks a capability rather than doing either itself. The native host serves it
//! from the `contract-checker` WebAssembly component, which reaches the
//! workspace and starts processes only through imports the host admits; a host
//! that cannot run checks simply has no checker, and a contract cannot start
//! there.

use async_trait::async_trait;
use trogonai_harness_types::contract::{Baseline, ContractVerdict, TaskContract};

use crate::cancel::CancelToken;

/// Why a checker could not answer.
///
/// None of these is a verdict: a checker that cannot read the workspace or
/// start its component has not found the contract unmet, and the caller reports
/// the run as unable to judge rather than as failed by the model.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckerError {
    /// The checker's component could not be started or stopped mid-call.
    #[error("the contract checker failed: {0}")]
    Failed(String),
    /// A protected file could not be read to digest it.
    #[error("the contract checker could not read `{path}`: {reason}")]
    Unreadable {
        /// The workspace-relative path.
        path: String,
        /// What reading it said.
        reason: String,
    },
    /// The caller stopped the evaluation.
    #[error("the contract evaluation was cancelled")]
    Cancelled,
}

/// Something that digests protected files and runs acceptance checks.
///
/// The futures are not `Send`, like the agent's other runtime dependencies: the
/// turn that awaits them is not moved between threads.
#[async_trait(?Send)]
pub trait ContractChecker: Send + Sync {
    /// The digests of every file the contract protects, as they are now.
    ///
    /// # Errors
    ///
    /// Returns [`CheckerError`] when a protected file cannot be read or the
    /// checker cannot run.
    async fn baseline(&self, contract: &TaskContract) -> Result<Baseline, CheckerError>;

    /// Whether the contract holds against the workspace as it is now.
    ///
    /// A checker compares the protected files against `baseline` first and
    /// returns [`ContractVerdict::Tampered`] without running any check when they
    /// differ: a check whose inputs were rewritten would only report what the
    /// rewrite says.
    ///
    /// # Errors
    ///
    /// Returns [`CheckerError`] when the evaluation could not be completed.
    async fn evaluate(
        &self,
        contract: &TaskContract,
        baseline: &Baseline,
        cancel: &CancelToken,
    ) -> Result<ContractVerdict, CheckerError>;
}

#[cfg(feature = "memory")]
pub use scripted::ScriptedContractChecker;

#[cfg(feature = "memory")]
mod scripted;
