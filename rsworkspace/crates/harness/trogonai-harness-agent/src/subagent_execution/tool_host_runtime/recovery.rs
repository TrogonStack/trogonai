//! Reconciling a session's tree once, after the process that last touched it
//! went away.
//!
//! The state left behind is the point. A pass that reconciled everything leaves
//! the host [`RecoveryState::Complete`] and nothing runs again. A pass that
//! failed and a pass that merely left something unreconciled both leave it
//! [`RecoveryState::Deferred`], which is not a terminal state: a later explicit
//! trigger starts another pass, while a later automatic one still does nothing.
//! That is how a tree nobody could fully reconcile at startup still gets
//! reconciled by the first operation that actually needs it.
//!
//! # What is not here yet
//!
//! # The background half, without a background thread
//!
//! `requestBackgroundRecovery` and `backgroundRecoveryMain` are here, but not
//! as a thread. `trogonai-harness-agent` and `trogonai-harness-subagent` are both in the wasm build list,
//! where `std::thread::spawn` does not exist, and a child turn's future is
//! `!Send` in any case, so it could not be moved to another thread even with a
//! seam for one. The owner is cooperative instead: the automatic trigger
//! admits a pass and hands back a future, and the pass runs the next time the
//! owner polls it rather than the moment a thread is scheduled. For an
//! embedder that keeps polling, which the CLI does, that is the same
//! observable ordering.

use trogonai_harness_subagent::execution::recovery::{RecoveryError, RecoveryReport};
use trogonai_harness_subagent::tool_host::recovery::{
    RecoveryFinishOutcome, RecoveryStartDecision, RecoveryState, RecoveryTrigger, decide_recovery_start,
    recovery_state_after_finish,
};

use trogonai_harness_host::trace_log;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::subagent_execution::owner::{Owner, ResumeAccess};
use crate::subagent_execution::tool_host_runtime::runtime::Runtime;

use crate::subagent_execution::tool_host_runtime::constants::TRACE_SCOPE;

/// Whatever can walk a session's tree and put its children back in order.
///
/// The trait is not here because a second implementor is expected; it is here because the three
/// outcomes the state machine in this file exists to tell apart are not all reachable through
/// an owner on demand. A pass that ran and left something unreconciled needs state only the
/// owner's own module can set, and a pass that could not run at all needs a store that fails,
/// which nothing in the workspace can currently be asked to do. Take this trait away and the
/// `Err` and the incomplete arms of `Runtime::run_recovery_locked` stop being testable, which
/// is to say the coupling this file is made of stops being pinned.
#[async_trait::async_trait(?Send)]
pub trait TreeRecovery {
    /// Reconciles every child hanging off `root_id`, and says what it found.
    ///
    /// # Errors
    ///
    /// [`RecoveryError`] when the pass could not run at all, as distinct from a
    /// pass that ran and left something unreconciled, which is a report.
    async fn recover_tree(
        &mut self,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        timestamp_ms: UnixMillis,
    ) -> Result<RecoveryReport, RecoveryError>;
}

#[async_trait::async_trait(?Send)]
impl TreeRecovery for Owner<'_> {
    async fn recover_tree(
        &mut self,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        timestamp_ms: UnixMillis,
    ) -> Result<RecoveryReport, RecoveryError> {
        Owner::recover_tree(self, access, host, root_id, timestamp_ms).await
    }
}

/// A background pass that has been admitted and not yet run.
///
/// Carrying the timestamp the pass was admitted for, rather than letting the
/// caller supply one at poll time, is what stops a pass from being run against
/// a clock reading that has nothing to do with the trigger that admitted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a pass that is admitted and never run leaves the host scheduled forever"]
pub struct ScheduledRecovery {
    /// When the trigger that admitted this pass fired.
    timestamp_ms: UnixMillis,
}

/// The pass this caller is running, which settles the host however it ends.
///
/// A caller whose future is dropped mid-pass never reaches the code that
/// records an outcome, and anybody parked on the pass would wait for ever. So
/// a pass dropped unfinished leaves the host [`RecoveryState::Deferred`], which
/// lets the next explicit caller try again, and wakes everybody parked on it.
struct RunningPass<'runtime, 'call> {
    runtime: &'runtime Runtime<'call>,
}

impl<'runtime, 'call> RunningPass<'runtime, 'call> {
    fn claim(runtime: &'runtime Runtime<'call>) -> Self {
        runtime.recovery_state.set(RecoveryState::Running);
        Self { runtime }
    }

    fn finish(self, outcome: RecoveryFinishOutcome) {
        self.runtime.recovery_state.set(recovery_state_after_finish(outcome));
    }
}

impl Drop for RunningPass<'_, '_> {
    fn drop(&mut self) {
        if self.runtime.recovery_state.get() == RecoveryState::Running {
            self.runtime
                .recovery_state
                .set(recovery_state_after_finish(RecoveryFinishOutcome::Failed));
        }
        for waker in self.runtime.recovery_waiters.take() {
            waker.wake();
        }
    }
}

impl Runtime<'_> {
    /// Reconciles the tree now, for a caller that cannot be answered until it
    /// has been.
    ///
    /// A host that has already reconciled returns an empty report rather than
    /// an error: the caller asked for the tree to be in order, and it is.
    ///
    /// A caller that finds a pass only scheduled runs it instead of waiting, because the
    /// scheduled pass is a future nobody may be polling, and waiting on it would hang rather
    /// than block. [`Runtime::background_recovery_main`] then finds the work done.
    ///
    /// # Errors
    ///
    /// [`RecoveryError`] when the pass could not run. The host is left
    /// [`RecoveryState::Deferred`] either way, so the next explicit caller
    /// tries again.
    pub async fn reconcile_after_restart(
        &self,
        recovery: &mut dyn TreeRecovery,
        access: &ResumeAccess<'_>,
        timestamp_ms: UnixMillis,
    ) -> Result<RecoveryReport, RecoveryError> {
        loop {
            match decide_recovery_start(self.recovery_state.get(), RecoveryTrigger::Explicit) {
                RecoveryStartDecision::NoEffect => return Ok(RecoveryReport::default()),
                RecoveryStartDecision::Wait if self.recovery_state.get() == RecoveryState::Running => {
                    self.running_pass_settled().await;
                }
                RecoveryStartDecision::Start | RecoveryStartDecision::Wait => {
                    let pass = RunningPass::claim(self);
                    return self.run_recovery_locked(pass, recovery, access, timestamp_ms).await;
                }
                RecoveryStartDecision::Schedule => {
                    unreachable!("only an automatic trigger schedules, and this one is explicit")
                }
            }
        }
    }

    /// Resolves once the pass running now has ended, however it ended.
    async fn running_pass_settled(&self) {
        std::future::poll_fn(|context| {
            if self.recovery_state.get() != RecoveryState::Running {
                return std::task::Poll::Ready(());
            }
            let mut waiters = self.recovery_waiters.borrow_mut();
            if !waiters.iter().any(|waker| waker.will_wake(context.waker())) {
                waiters.push(context.waker().clone());
            }
            std::task::Poll::Pending
        })
        .await;
    }

    /// Runs the pass this caller has just been admitted to run.
    ///
    /// # Errors
    ///
    /// [`RecoveryError`] as the pass refused it, after the host has been left
    /// [`RecoveryState::Deferred`].
    async fn run_recovery_locked(
        &self,
        pass: RunningPass<'_, '_>,
        recovery: &mut dyn TreeRecovery,
        access: &ResumeAccess<'_>,
        timestamp_ms: UnixMillis,
    ) -> Result<RecoveryReport, RecoveryError> {
        let report = match recovery
            .recover_tree(access, self.host, &self.root_id, timestamp_ms)
            .await
        {
            Ok(report) => report,
            Err(error) => {
                pass.finish(RecoveryFinishOutcome::Failed);
                return Err(error);
            }
        };
        // Before the pass is marked done, so a caller waiting on the pass
        // finds the worktrees of children it finished already settled. Only
        // when the pass finished something: passes also run while siblings
        // are live, and sweeping the tree then made a running isolated
        // child's turn fail (seen live with two children started together).
        if report.work_completed > 0 {
            self.settle_recovered_worktrees().await;
        }
        pass.finish(if report.fully_reconciled() {
            RecoveryFinishOutcome::FullyReconciled
        } else {
            RecoveryFinishOutcome::Incomplete
        });
        Ok(report)
    }

    /// Admits a pass to run in the background, without waiting for it.
    ///
    /// [`None`] when there is nothing worth doing, which is the common case
    /// once a host has reconciled. Otherwise the pass is admitted and the
    /// admission is handed back, to be run by
    /// [`Runtime::background_recovery_main`] the next time the owner polls.
    pub fn request_background_recovery(&self, timestamp_ms: UnixMillis) -> Option<ScheduledRecovery> {
        match decide_recovery_start(self.recovery_state.get(), RecoveryTrigger::Automatic) {
            RecoveryStartDecision::NoEffect => None,
            RecoveryStartDecision::Schedule => {
                self.recovery_state.set(RecoveryState::Scheduled);
                Some(ScheduledRecovery { timestamp_ms })
            }
            RecoveryStartDecision::Start | RecoveryStartDecision::Wait => {
                unreachable!("an automatic trigger only ever schedules or does nothing")
            }
        }
    }

    /// Runs a pass that was admitted earlier, and writes down what it came to.
    ///
    /// This is the future the owner holds. Nothing is returned, because nobody
    /// is waiting on the answer: a background pass exists to leave the tree in
    /// order, and what it came to is a trace line rather than a result.
    ///
    /// Here the admission and the poll are separated by however long the owner takes to get to
    /// it, and an explicit caller arriving in that gap runs the pass itself. So the assert is a
    /// check, and finding the work already done is a normal outcome rather than a broken
    /// invariant.
    pub async fn background_recovery_main(
        &self,
        scheduled: ScheduledRecovery,
        recovery: &mut dyn TreeRecovery,
        access: &ResumeAccess<'_>,
    ) {
        if self.recovery_state.get() != RecoveryState::Scheduled {
            return;
        }
        let pass = RunningPass::claim(self);
        let report = match self
            .run_recovery_locked(pass, recovery, access, scheduled.timestamp_ms)
            .await
        {
            Ok(report) => report,
            Err(error) => {
                trace_log!(
                    self.host.tracer,
                    TRACE_SCOPE,
                    "background host recovery deferred root_id={} trigger=automatic \
                     state=deferred outcome={}",
                    self.root_id.as_str(),
                    error
                );
                return;
            }
        };
        trace_log!(
            self.host.tracer,
            TRACE_SCOPE,
            "background host recovery finished root_id={} trigger=automatic state={:?} \
             changed={} interrupted={} completed={} busy={} failed={}",
            self.root_id.as_str(),
            self.recovery_state.get(),
            report.sessions_changed,
            report.work_interrupted,
            report.work_completed,
            report.sessions_external_busy,
            report.sessions_failed
        );
    }

    /// Reconciles the tree if it has not been, for a caller that wants the work
    /// done but is not reporting on it.
    ///
    /// A failure here is written down and dropped on purpose. The operation
    /// that triggered this asked for something else, and failing it because a
    /// speculative pass could not run would turn a recoverable tree into a
    /// broken call. The host is left deferred, so the next caller that does
    /// depend on the answer will get one.
    pub async fn recover_if_needed(
        &self,
        recovery: &mut dyn TreeRecovery,
        access: &ResumeAccess<'_>,
        timestamp_ms: UnixMillis,
    ) {
        if let Err(error) = self.reconcile_after_restart(recovery, access, timestamp_ms).await {
            trace_log!(
                self.host.tracer,
                TRACE_SCOPE,
                "lazy host recovery failed root_id={} outcome={}",
                self.root_id.as_str(),
                error
            );
        }
    }
}
