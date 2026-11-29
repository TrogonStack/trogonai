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
