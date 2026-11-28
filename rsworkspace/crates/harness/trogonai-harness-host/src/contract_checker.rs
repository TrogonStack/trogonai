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
mod scripted {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use trogonai_harness_types::contract::{Baseline, ContractVerdict, TaskContract};

    use super::{CheckerError, ContractChecker};
    use crate::cancel::CancelToken;

    /// A checker that answers from a script, for tests of the code that
    /// consumes the capability.
    ///
    /// Each evaluation takes the next scripted answer; once the script has run
    /// out, the last answer repeats, so a test that only cares about the first
    /// few attempts need not script every one.
    #[derive(Debug, Default)]
    pub struct ScriptedContractChecker {
        state: Mutex<State>,
    }

    #[derive(Debug, Default)]
    struct State {
        baseline: Baseline,
        answers: Vec<Result<ContractVerdict, CheckerError>>,
        next: usize,
        evaluations: usize,
    }

    impl ScriptedContractChecker {
        /// A checker whose baseline is empty and that has nothing scripted.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// The same checker, reporting `baseline` when asked for one.
        #[must_use]
        pub fn with_baseline(self, baseline: Baseline) -> Self {
            self.lock().baseline = baseline;
            self
        }

        /// The same checker, answering the next evaluation with `verdict`.
        #[must_use]
        pub fn answering(self, verdict: ContractVerdict) -> Self {
            self.lock().answers.push(Ok(verdict));
            self
        }

        /// The same checker, failing the next evaluation with `error`.
        #[must_use]
        pub fn failing(self, error: CheckerError) -> Self {
            self.lock().answers.push(Err(error));
            self
        }

        /// How many evaluations were asked for.
        #[must_use]
        pub fn evaluations(&self) -> usize {
            self.lock().evaluations
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, State> {
            self.state.lock().expect("scripted contract checker poisoned")
        }
    }

    #[async_trait(?Send)]
    impl ContractChecker for ScriptedContractChecker {
        async fn baseline(&self, _contract: &TaskContract) -> Result<Baseline, CheckerError> {
            Ok(self.lock().baseline.clone())
        }

        async fn evaluate(
            &self,
            _contract: &TaskContract,
            _baseline: &Baseline,
            cancel: &CancelToken,
        ) -> Result<ContractVerdict, CheckerError> {
            if cancel.is_cancelled() {
                return Err(CheckerError::Cancelled);
            }
            let mut state = self.lock();
            state.evaluations += 1;
            let Some(last) = state.answers.len().checked_sub(1) else {
                return Err(CheckerError::Failed("nothing scripted".to_owned()));
            };
            let index = state.next.min(last);
            state.next += 1;
            state.answers[index].clone()
        }
    }
}
