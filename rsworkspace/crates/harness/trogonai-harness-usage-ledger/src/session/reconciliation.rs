//! Chasing down what a session's generations actually cost.
//!
//! The loop is deliberately patient and deliberately bounded. Patient, because a
//! generation the gateway has not finished writing up is normal and asking again
//! is the whole answer; bounded, because a session that never resolves must
//! still be able to say so rather than ask forever. What it will not do is guess:
//! a generation it cannot get an account of is dropped from the pending list and
//! the ledger stops vouching for the total, which is a smaller lie than a total
//! that quietly omits it.

use crate::session::constants::RETRY_SLICE;
pub use crate::session::constants::{MAX_ATTEMPTS, RETRY_WAIT, SHUTDOWN_BUDGET};
use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::pin::pin;

use futures_util::future::{Either, select};
use sha2::{Digest as _, Sha256};
use trogonai_harness_host::{CancelToken, Timer, Tracer, trace_log};
use trogonai_harness_types::Credential;

use super::TRACE_SCOPE;
use crate::generation::lookup::LookupOutcome;
use crate::generation::provider::{GenerationUsageProvider, LookupError, LookupRequest};
use crate::session::ledger::Ledger;
use crate::session::usage::PendingGeneration;

/// Asks a gateway what a session's outstanding generations cost.
pub struct Reconciler<'a> {
    ledger: &'a RefCell<Ledger>,
    provider: &'a dyn GenerationUsageProvider,
    timer: &'a dyn Timer,
    tracer: Tracer,
}

impl<'a> Reconciler<'a> {
    /// Builds a reconciler that settles `ledger` by asking `provider`.
    #[must_use]
    pub fn new(ledger: &'a RefCell<Ledger>, provider: &'a dyn GenerationUsageProvider, timer: &'a dyn Timer) -> Self {
        Self {
            ledger,
            provider,
            timer,
            tracer: Tracer::disabled(),
        }
    }

    /// Reports what each round concluded.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Settles every pending generation it can, and returns when there is
    /// nothing left to ask about, nothing left worth asking again, or the
    /// caller has asked it to stop.
    ///
    /// The ledger is borrowed to read the pending list and borrowed again to
    /// record each answer, never across a lookup: a session mid-turn has to be able to
    /// reserve invocations while this is waiting on the network.
    pub async fn run(&self, credential: &Credential, cancel: &CancelToken, max_attempts: usize) {
        if cancel.is_cancelled() {
            return;
        }

        for attempt in 0..max_attempts {
            if cancel.is_cancelled() {
                return;
            }

            let pending = self.pending();
            if pending.is_empty() {
                return;
            }

            let mut retry_needed = false;
            for entry in &pending {
                match self.settle(credential, entry, attempt).await {
                    Settled::Stopped => return,
                    Settled::AskAgain => retry_needed = true,
                    Settled::Done => {}
                }
            }

            if !retry_needed {
                return;
            }
            if attempt + 1 < max_attempts && !self.wait(cancel).await {
                return;
            }
        }
    }

    /// Asks about one generation and records whatever came back.
    async fn settle(&self, credential: &Credential, entry: &PendingGeneration, attempt: usize) -> Settled {
        let round = attempt + 1;
        let outcome = self
            .provider
            .lookup(LookupRequest {
                credential,
                team: entry.team.as_ref(),
                origin: entry.origin.as_str(),
                generation: &entry.id,
            })
            .await;

        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(LookupError::Cancelled) => return Settled::Stopped,
            Err(error) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage generation lookup failed attempt={round} reason={error}"
                );
                return Settled::AskAgain;
            }
        };

        match outcome {
            LookupOutcome::Retry => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage generation lookup retry attempt={round}"
                );
                Settled::AskAgain
            }
            LookupOutcome::PreservePending => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage generation lookup preserved attempt={round}"
                );
                Settled::Done
            }
            LookupOutcome::Reject => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage generation lookup rejected attempt={round}"
                );
                self.ledger.borrow_mut().reject_pending_generation(&entry.id);
                Settled::Done
            }
            LookupOutcome::Found(record) => {
                let mut ledger = self.ledger.borrow_mut();
                if let Err(error) = ledger.apply_generation(&record) {
                    trace_log!(self.tracer, TRACE_SCOPE, "usage generation apply failed reason={error}");
                    ledger.mark_billing_incomplete();
                }
                Settled::Done
            }
        }
    }

    /// The generations the ledger is still waiting on.
    fn pending(&self) -> Vec<PendingGeneration> {
        self.ledger.borrow_mut().pending().to_vec()
    }

    /// Waits before the next round, and reports whether it is still worth having.
    ///
    /// The wait is sliced so a caller that gives up is noticed within a slice
    /// rather than at the end of the whole interval.
    async fn wait(&self, cancel: &CancelToken) -> bool {
        let slices = RETRY_WAIT.as_millis() / RETRY_SLICE.as_millis();
        for _ in 0..slices {
            if cancel.is_cancelled() {
                return false;
            }
            self.timer.sleep(RETRY_SLICE).await;
        }
        !cancel.is_cancelled()
    }
}

/// What asking about one generation settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settled {
    /// There is nothing more to do about this one.
    Done,
    /// The gateway has no answer yet, so the round is worth repeating.
    AskAgain,
    /// The caller asked to stop.
    Stopped,
}

/// The same credential twice, without keeping the credential.
///
/// Deciding whether an offered key is the one already in use means comparing
/// it to something, and the thing compared against outlives every request it
/// was used for. A digest answers that question and cannot answer any other.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CredentialDigest([u8; 32]);

impl CredentialDigest {
    /// The digest of this credential.
    #[must_use]
    pub fn of(credential: &Credential) -> Self {
        let mut digest = Sha256::new();
        digest.update(credential.expose().as_bytes());
        Self(digest.finalize().into())
    }
}

impl fmt::Debug for CredentialDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CredentialDigest(redacted)")
    }
}

/// Whether a worker is settling generations right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    /// Nothing is settling generations.
    Idle,
    /// A worker is settling generations with the credential in use.
    Running,
}

/// What a credential update asks of the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconciliationOrder {
    /// The credential is not adopted, and whatever is running keeps running.
    Refused,
    /// The credential is the one in use, and the worker running for it stays.
    Unchanged,
    /// Stop whatever is running and settle what is pending with this credential.
    Restart,
    /// Stop whatever is running and start nothing.
    Stop,
}

/// Decides which credential settles a session's pending generations.
///
/// Two things offer a credential: the host, which knows the authoritative one,
/// and a producer partway through a turn, which knows the one it was given. A
/// producer must not be able to reinstate a key the host has taken away, and a
/// key that is merely being rotated must not overwrite one that has since been
/// replaced by something else. Both rules are here, and the worker's lifetime
/// is the caller's: it acts on the order it is given.
///
/// None of those are here. A worker is a future, so stopping one is dropping it, and there is
/// nothing to join and no flag to poll to find out whether the join can proceed.
#[derive(Debug, Clone, Default)]
pub struct ReconciliationSupervisor {
    active: Option<CredentialDigest>,
    blocked: bool,
    epoch: u64,
}

impl ReconciliationSupervisor {
    /// A session that has settled nothing and is not blocked.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many times work has been offered.
    ///
    /// A worker reads this before a round and again after it: a number that
    /// moved means work arrived while the round was finishing, and finishing is
    /// exactly when that work would otherwise be lost.
    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Whether work arrived since the epoch a worker last observed.
    #[must_use]
    pub const fn work_arrived_since(&self, observed: u64) -> bool {
        self.epoch != observed
    }

    /// A producer offering the credential it was handed.
    pub fn offer(&mut self, credential: &Credential, worker: WorkerState) -> ReconciliationOrder {
        self.update(CredentialDigest::of(credential), false, None, worker)
    }

    /// The host installing the authoritative credential, whatever came before.
    pub fn install(&mut self, credential: &Credential, worker: WorkerState) -> ReconciliationOrder {
        self.update(CredentialDigest::of(credential), true, None, worker)
    }

    /// A producer rotating a key, which holds only while that key is the one in use.
    pub fn rotate(
        &mut self,
        expected: &Credential,
        refreshed: &Credential,
        worker: WorkerState,
    ) -> ReconciliationOrder {
        self.update(
            CredentialDigest::of(refreshed),
            true,
            Some(CredentialDigest::of(expected)),
            worker,
        )
    }

    /// Stops the worker without saying anything about the credential.
    pub const fn cancel(&mut self) -> ReconciliationOrder {
        ReconciliationOrder::Stop
    }

    /// Stops the worker and refuses producers until the host installs a credential.
    ///
    /// This is what a host does when it learns the key it handed out is no
    /// longer good: a producer partway through a turn is still holding that key
    /// and would otherwise put it straight back.
    pub const fn clear(&mut self) -> ReconciliationOrder {
        self.epoch += 1;
        self.active = None;
        self.blocked = true;
        ReconciliationOrder::Stop
    }

    /// The one rule every offer goes through.
    fn update(
        &mut self,
        digest: CredentialDigest,
        replace_existing: bool,
        expected: Option<CredentialDigest>,
        worker: WorkerState,
    ) -> ReconciliationOrder {
        let authoritative = replace_existing && expected.is_none();
        if self.blocked && !authoritative {
            return ReconciliationOrder::Refused;
        }
        if authoritative {
            self.blocked = false;
        }

        let same_credential = self.active == Some(digest);
        if let Some(active) = self.active
            && !same_credential
        {
            if !replace_existing {
                return ReconciliationOrder::Refused;
            }
            if let Some(expected) = expected
                && active != expected
            {
                return ReconciliationOrder::Refused;
            }
        }

        self.epoch += 1;
        self.active = Some(digest);
        if same_credential && worker == WorkerState::Running {
            return ReconciliationOrder::Unchanged;
        }
        ReconciliationOrder::Restart
    }
}

/// What a shutdown drain found the worker doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownOutcome {
    /// The worker finished inside the budget.
    Finished,
    /// The budget ran out and the worker was stopped where it stood.
    Abandoned,
}

/// Gives the worker a bounded drain, then stops it.
///
/// A one-shot host has to persist what a prompt produced without turning exit
/// into an API wait, so the round gets [`SHUTDOWN_BUDGET`] and no more. The
/// reference polls a done flag every five milliseconds because it has a thread
/// to join; here the budget is a wait against the worker itself, and abandoning
/// it is dropping it.
pub async fn finish_before_shutdown<F>(worker: F, timer: &dyn Timer) -> ShutdownOutcome
where
    F: Future<Output = ()>,
{
    let worker = pin!(worker);
    let budget = pin!(timer.sleep(SHUTDOWN_BUDGET));
    match select(worker, budget).await {
        Either::Left(_) => ShutdownOutcome::Finished,
        Either::Right(_) => ShutdownOutcome::Abandoned,
    }
}

#[cfg(test)]
mod tests;
