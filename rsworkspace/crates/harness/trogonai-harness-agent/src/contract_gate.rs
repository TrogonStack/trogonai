//! Holding a turn to its task contract.
//!
//! When the model claims it is done, the turn does not take its word for it:
//! the contract's checker digests the protected files and runs the acceptance
//! checks, and only a met contract lets the turn finish as completed. A failed
//! check sends its report back to the model and the turn goes on, until the
//! contract's attempt budget or the turn's step budget runs out; a protected
//! file that changed ends the turn at once, because a run that rewrote what
//! judges it cannot be trusted to judge itself.
//!
//! This is separate from the `Stop` hook on purpose. A `Stop` handler is a
//! person's extension and is asked once per turn; the contract is the harness's
//! own definition of done, with its own budget, and the two must not spend each
//! other's.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use trogonai_harness_host::{CancelToken, CheckerError, ContractChecker, TraceContext, Tracer, trace_event};
use trogonai_harness_session::task_contract::TaskContractRecord;
use trogonai_harness_types::contract::{Baseline, CheckOutcome, CheckReport, ContractVerdict, TaskContract};

pub use crate::constants::MAX_REPORT_BYTES;

/// A contract a run is held to, with what it was measured against when it started.
///
/// Built only by [`ActiveContract::activate`] or [`ActiveContract::restore`],
/// so a contract that is active always has a checker and a baseline: a run
/// cannot be held to checks nobody can run, or protected against changes nobody
/// recorded a starting point for.
///
/// The claims spent live here rather than in one turn's state, because the
/// budget belongs to the contract: a person's next message starts a new turn,
/// not a new allowance.
pub struct ActiveContract {
    /// The terms and the baseline, which only ever tighten. Kept apart from the
    /// spend so neither lock is ever needed while the other is held.
    terms: Mutex<Terms>,
    checker: Arc<dyn ContractChecker>,
    spent: Mutex<ContractGateState>,
}

#[derive(Debug, Clone)]
struct Terms {
    contract: TaskContract,
    baseline: Baseline,
}

impl std::fmt::Debug for ActiveContract {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActiveContract")
            .field("terms", &self.terms())
            .finish_non_exhaustive()
    }
}

/// Why a contract could not be tightened.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TightenError {
    /// The new terms would release the run from something it is held to.
    #[error("the change would loosen the contract, which only an approval can do")]
    Loosens,
    /// The new terms are not a contract at all.
    #[error(transparent)]
    Invalid(#[from] trogonai_harness_types::contract::ContractError),
    /// The newly protected files could not be measured.
    #[error(transparent)]
    Unmeasured(#[from] CheckerError),
    /// The contract changed while the newly protected files were measured.
    #[error("the contract changed while it was being tightened; try again")]
    Changed,
}

impl ActiveContract {
    /// Starts holding a run to `contract`, recording the protected files as
    /// they are now.
    ///
    /// # Errors
    ///
    /// Returns [`CheckerError`] when the checker cannot digest the protected
    /// files; the run should not start, since nothing could later tell whether
    /// they changed.
    pub async fn activate(contract: TaskContract, checker: Arc<dyn ContractChecker>) -> Result<Self, CheckerError> {
        let baseline = checker.baseline(&contract).await?;
        Ok(Self {
            terms: Mutex::new(Terms { contract, baseline }),
            checker,
            spent: Mutex::new(ContractGateState::default()),
        })
    }

    /// Holds the run to `next`, which must tighten the current terms.
    ///
    /// Only files under newly protected patterns are measured; every file the
    /// contract already protected keeps the digest it started with, so
    /// tightening can never bless a change made since.
    ///
    /// # Errors
    ///
    /// Returns [`TightenError::Loosens`] for terms that are not a tightening,
    /// and the checker's error when the newly protected files cannot be read.
    pub async fn tighten(&self, next: TaskContract) -> Result<(), TightenError> {
        let current = self.terms();
        if !next.tightens(&current.contract) {
            return Err(TightenError::Loosens);
        }
        let added: Vec<_> = next
            .protected()
            .iter()
            .filter(|pattern| !current.contract.protected().contains(pattern))
            .cloned()
            .collect();
        let measured = if added.is_empty() {
            Baseline::default()
        } else {
            let probe = TaskContract::new(
                next.id().clone(),
                next.goal(),
                next.checks().to_vec(),
                added,
                next.budget(),
            )?;
            self.checker.baseline(&probe).await?
        };
        let mut terms = self.terms.lock().unwrap_or_else(PoisonError::into_inner);
        if terms.contract != current.contract || terms.baseline != current.baseline {
            return Err(TightenError::Changed);
        }
        *terms = Terms {
            baseline: current.baseline.merged(&measured),
            contract: next,
        };
        Ok(())
    }

    fn terms(&self) -> Terms {
        self.terms.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Holds a run to a contract a session already recorded, measured against
    /// the baseline it was recorded with and with its claims still spent.
    ///
    /// No baseline is taken: the protected files are judged against what they
    /// held when the contract first started, so a change made while the session
    /// was closed is still a change.
    #[must_use]
    pub fn restore(record: &TaskContractRecord, checker: Arc<dyn ContractChecker>) -> Self {
        Self {
            terms: Mutex::new(Terms {
                contract: record.contract().clone(),
                baseline: record.baseline().clone(),
            }),
            checker,
            spent: Mutex::new(ContractGateState {
                attempts_used: record.claims_used(),
                last_verdict: None,
            }),
        }
    }

    /// The snapshot a session records: the contract, its baseline and the
    /// claims spent so far.
    #[must_use]
    pub fn record(&self) -> TaskContractRecord {
        let terms = self.terms();
        TaskContractRecord::new(terms.contract, terms.baseline, self.claims_used())
    }

    /// How many completion claims have been judged against this contract.
    #[must_use]
    pub fn claims_used(&self) -> u8 {
        self.spent().attempts_used
    }

    fn spent(&self) -> std::sync::MutexGuard<'_, ContractGateState> {
        // A panic mid-judgement leaves a count that is at worst one high, which
        // is the safe direction for a budget.
        self.spent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Evaluates the current workspace against the original protected-file baseline
    /// without submitting a completion claim or spending an attempt.
    ///
    /// # Errors
    ///
    /// Returns an error if the active terms differ from the ones the caller
    /// authorized for this extra evaluation, or if the checker cannot run.
    pub async fn verify_workspace(
        &self,
        authorized: &TaskContract,
        cancel: &CancelToken,
    ) -> Result<ContractVerdict, CheckerError> {
        let terms = self.terms();
        if terms.contract != *authorized {
            return Err(CheckerError::Failed("the active contract terms changed".into()));
        }
        self.checker.evaluate(&terms.contract, &terms.baseline, cancel).await
    }

    /// The contract, as it stands now.
    #[must_use]
    pub fn contract(&self) -> TaskContract {
        self.terms().contract
    }

    /// The protected files as they were when each was first protected.
    #[must_use]
    pub fn baseline(&self) -> Baseline {
        self.terms().baseline
    }
}

/// The contract a run is held to, shared by the turn loop and whatever may
/// change it mid-turn.
///
/// A turn reads the slot on every step, so a contract a tool activates, or
/// tightens, governs the run from the next step on.
#[derive(Clone, Default)]
pub struct ContractSlot(Arc<Mutex<Option<Arc<ActiveContract>>>>);

impl std::fmt::Debug for ContractSlot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_tuple("ContractSlot").field(&self.current()).finish()
    }
}

impl ContractSlot {
    /// A slot already holding `active`.
    #[must_use]
    pub fn holding(active: Arc<ActiveContract>) -> Self {
        let slot = Self::default();
        slot.hold(active);
        slot
    }

    /// The contract held now, if any.
    #[must_use]
    pub fn current(&self) -> Option<Arc<ActiveContract>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Holds the run to `active` from now on, replacing any contract before it.
    pub fn hold(&self, active: Arc<ActiveContract>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(active);
    }
}

/// What a run is held to, given what its session recorded and what its caller
/// named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractStart {
    /// No contract at all.
    Unheld,
    /// A new contract, measured from the protected files as they are now.
    Activate(TaskContract),
    /// The contract the session already recorded, with its baseline and spent
    /// claims, then held to `tightened` when the caller named a tighter version.
    Restore {
        /// What the session recorded.
        record: TaskContractRecord,
        /// The caller's tighter terms, when they differ from the record's.
        tightened: Option<TaskContract>,
    },
}

/// A caller named the session's contract with terms that would loosen it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the named contract changes the terms of contract `{0}`, which this session is already \
     held to, in a way that would loosen them; give the new contract its own id"
)]
pub struct ContractConflictError(pub trogonai_harness_types::ContractId);

/// Decides what a run is held to.
///
/// A recorded contract is never measured again: restoring it keeps the baseline
/// it started with, so a protected file changed while the session was closed is
/// still caught. A contract under a new id replaces it. One that reuses the id
/// may only tighten it; anything else would quietly loosen or reset what the
/// session already agreed to.
///
/// # Errors
///
/// Returns [`ContractConflictError`] for a same-named contract whose terms are not a
/// tightening of the recorded one.
pub fn contract_start(
    stored: Option<TaskContractRecord>,
    given: Option<TaskContract>,
) -> Result<ContractStart, ContractConflictError> {
    match (stored, given) {
        (None, None) => Ok(ContractStart::Unheld),
        (None, Some(given)) => Ok(ContractStart::Activate(given)),
        (Some(record), None) => Ok(ContractStart::Restore {
            record,
            tightened: None,
        }),
        (Some(record), Some(given)) if record.contract().id() != given.id() => Ok(ContractStart::Activate(given)),
        (Some(record), Some(given)) if *record.contract() == given => Ok(ContractStart::Restore {
            record,
            tightened: None,
        }),
        (Some(record), Some(given)) if given.tightens(record.contract()) => Ok(ContractStart::Restore {
            record,
            tightened: Some(given),
        }),
        (Some(record), Some(_)) => Err(ContractConflictError(record.contract().id().clone())),
    }
}

/// What a contract has spent.
///
/// Kept apart from the `Stop` hook's state and never reset by steering or by a
/// new turn: a person adding a message changes what the model should do next,
/// not how many times it has already claimed to be done.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ContractGateState {
    attempts_used: u8,
    last_verdict: Option<&'static str>,
}

/// What the gate decided about one completion claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimJudgement {
    /// The contract holds; the turn may finish as completed.
    Accepted,
    /// The contract does not hold yet; the turn goes on with this message.
    Retry {
        /// What the model is told before its next step.
        continuation: String,
    },
    /// The contract does not hold and the turn may not try again.
    Unmet {
        /// What the person and the model's last answer are shown.
        report: String,
    },
    /// The turn was stopped while the checks ran.
    Stopped,
}

/// What judging one claim needs to reach.
pub struct ClaimSeams<'a> {
    /// What says the turn was stopped.
    pub cancel: &'a CancelToken,
    /// Where the runtime's own account of the judgement goes.
    pub tracer: &'a Tracer,
    /// Which turn and step the claim belongs to.
    pub context: TraceContext,
    /// Whether the turn is allowed a step after this one.
    pub can_continue: bool,
}

/// Judges one completion claim against the contract.
pub async fn judge_claim(active: &ActiveContract, seams: ClaimSeams<'_>) -> ClaimJudgement {
    let attempt = {
        let mut spent = active.spent();
        spent.attempts_used = spent.attempts_used.saturating_add(1);
        spent.attempts_used
    };
    let Terms { contract, baseline } = active.terms();
    let budget = contract.budget().get();
    let evaluated = active.checker.evaluate(&contract, &baseline, seams.cancel).await;
    let verdict = match evaluated {
        Ok(verdict) => verdict,
        Err(CheckerError::Cancelled) => return ClaimJudgement::Stopped,
        Err(error) => {
            // The checker failing is not the model failing: another attempt
            // would meet the same broken checker, so the turn ends and says why.
            active.spent().last_verdict = Some("unjudged");
            trace_judgement(seams.tracer, seams.context, active, attempt, "unjudged");
            return ClaimJudgement::Unmet {
                report: format!("Task contract `{}` could not be judged: {error}.", contract.id()),
            };
        }
    };
    active.spent().last_verdict = Some(verdict.label());
    trace_judgement(seams.tracer, seams.context, active, attempt, verdict.label());
    match verdict {
        ContractVerdict::Met { .. } => ClaimJudgement::Accepted,
        ContractVerdict::Tampered { .. } => ClaimJudgement::Unmet {
            report: render_report(&contract, &verdict, attempt),
        },
        ContractVerdict::Unmet { .. } => {
            let report = render_report(&contract, &verdict, attempt);
            if attempt < budget && seams.can_continue {
                ClaimJudgement::Retry {
                    continuation: format!(
                        "The task contract is not met yet, so the turn continues. Fix what the \
                         checks report below, then finish again. Do not change files the \
                         contract protects.\n\n{report}"
                    ),
                }
            } else {
                let why = if attempt >= budget {
                    "its attempts are used up"
                } else {
                    "the turn has no steps left"
                };
                ClaimJudgement::Unmet {
                    report: format!("{report}\n\nThe turn ends unmet because {why}."),
                }
            }
        }
    }
}

fn trace_judgement(tracer: &Tracer, context: TraceContext, active: &ActiveContract, attempt: u8, verdict: &str) {
    trace_event!(
        tracer,
        "contract",
        "judged",
        context,
        "contract={} attempt={attempt} budget={} verdict={verdict}",
        active.contract().id(),
        active.contract().budget().get()
    );
}

/// What the model is reminded of on every step while a contract is active.
///
/// Rendered from the contract and the turn's spend alone, so two steps in the
/// same state carry the same bytes, and kept out of the stable prefix so the
/// changing attempt count never invalidates a cached prompt.
#[must_use]
pub fn guidance(active: &ActiveContract) -> String {
    let state = active.spent().clone();
    let contract = &active.contract();
    let mut text = format!(
        "This run is held to task contract `{}`. It is finished only when every acceptance \
         check passes; the harness runs them when you say you are done.\n\nGoal: {}\n\nChecks:",
        contract.id(),
        contract.goal()
    );
    for check in contract.checks() {
        let _ = write!(text, "\n- `{}`: {}", check.id(), command_line(check));
    }
    if !contract.protected().is_empty() {
        text.push_str("\n\nProtected (do not change, create or delete files matching):");
        for pattern in contract.protected() {
            let _ = write!(text, "\n- `{}`", pattern.as_str());
        }
    }
    let budget = contract.budget().get();
    let _ = write!(text, "\n\nCompletion claims used: {} of {budget}.", state.attempts_used);
    if let Some(last) = state.last_verdict {
        let _ = write!(text, " Last verdict: {last}.");
    }
    text
}

fn command_line(check: &trogonai_harness_types::contract::AcceptanceCheck) -> String {
    std::iter::once(check.program())
        .chain(check.args().iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The report a verdict reads as, for the model and the person alike.
#[must_use]
pub fn render_report(contract: &TaskContract, verdict: &ContractVerdict, attempt: u8) -> String {
    let budget = contract.budget().get();
    let mut text = String::new();
    match verdict {
        ContractVerdict::Met { passed } => {
            let _ = write!(
                text,
                "Task contract `{}` is met: {} check(s) passed.",
                contract.id(),
                passed.len()
            );
        }
        ContractVerdict::Tampered { changes } => {
            let _ = write!(
                text,
                "Task contract `{}` is not met: files it protects changed, so its checks were \
                 not run.",
                contract.id()
            );
            for change in changes {
                let _ = write!(text, "\n- {} `{}`", change.kind().label(), change.path());
            }
        }
        ContractVerdict::Unmet { reports } => {
            let _ = write!(
                text,
                "Task contract `{}` is not met (claim {attempt} of {budget}).",
                contract.id()
            );
            for report in reports {
                render_check(&mut text, report);
            }
        }
    }
    cap_bytes(text, MAX_REPORT_BYTES)
}

fn render_check(text: &mut String, report: &CheckReport) {
    let id = report.id();
    match report.outcome() {
        CheckOutcome::Passed => {
            let _ = write!(text, "\n- `{id}` passed");
        }
        CheckOutcome::Failed { code, tail } => {
            match code {
                Some(code) => {
                    let _ = write!(text, "\n- `{id}` failed with exit code {code}");
                }
                None => {
                    let _ = write!(text, "\n- `{id}` failed without an exit code");
                }
            }
            push_tail(text, tail);
        }
        CheckOutcome::TimedOut { tail } => {
            let _ = write!(text, "\n- `{id}` timed out");
            push_tail(text, tail);
        }
        CheckOutcome::Unavailable { reason } => {
            let _ = write!(text, "\n- `{id}` could not start: {reason}");
        }
    }
}

fn push_tail(text: &mut String, tail: &str) {
    let tail = tail.trim_end();
    if tail.is_empty() {
        return;
    }
    text.push_str(":\n");
    for line in tail.lines() {
        text.push_str("    ");
        text.push_str(line);
        text.push('\n');
    }
    text.pop();
}

/// Cuts `text` to at most `limit` bytes on a character boundary, saying so.
fn cap_bytes(mut text: String, limit: usize) -> String {
    const CUT: &str = "\n[report cut to fit]";
    if text.len() <= limit {
        return text;
    }
    let mut end = limit.saturating_sub(CUT.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(CUT);
    text
}

#[cfg(test)]
mod tests;
