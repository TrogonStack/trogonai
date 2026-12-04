//! Ordinary execution resources issued by the canonical session backend.
use super::ResumeAccess;
use crate::subagent_execution::turn_context::{SessionWrite, TurnContext};
use std::sync::Arc;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::{
    durable_state::DurableSessionState,
    loaded_writable::LoadedWritableSession,
    resume::WritableResumeError,
    store::SessionStore,
    store_types::{ResumeTarget, SessionSummary},
    subagent_control::SubagentControlError,
    writable::SessionHost,
};
use trogonai_harness_subagent::scheduler_persistence::{ControlScope, NativeControlScope};
use trogonai_harness_subagent::scheduler_persistence::{LedgerScope, NativeLedgerScope};
use trogonai_harness_types::SessionId;

/// A resumed writer retained until execution and reconciliation finish.
pub trait OrdinarySessionResource {
    /// The freshly replayed durable state.
    fn state(&self) -> &DurableSessionState;
    /// Borrow the existing writer into the existing turn runner.
    fn turn<'a>(
        &'a mut self,
        max_history_turns: usize,
        session: SessionWrite<'a>,
        tracer: Arc<Tracer>,
    ) -> Result<TurnContext<'a>, trogonai_harness_session::runtime::InvalidContextHistoryStart>;
}

/// Issuance for ordinary execution, cancellation, and restart recovery.
#[async_trait::async_trait(?Send)]
pub trait OrdinaryExecutionPersistence {
    /// Resume with the canonical writer lock and original replay policy.
    async fn resume(
        &self,
        id: &SessionId,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
    ) -> Result<Box<dyn OrdinarySessionResource + '_>, WritableResumeError>;
    /// List the canonical resumable namespace.
    async fn list(&self, host: &SessionHost<'_>) -> Vec<SessionSummary>;
    /// Validate a read scope without acquiring a writer lock.
    async fn open_subagent_control_read_only(
        &self,
        id: &SessionId,
    ) -> Result<Box<dyn ControlScope + '_>, SubagentControlError>;
    /// Issue the existing runner's control and communication capability.
    async fn open_subagent_control_writable(
        &self,
        id: &SessionId,
    ) -> Result<Box<dyn ControlScope + '_>, SubagentControlError>;
    /// Issue the native communication resource pending runner ledger migration.
    async fn open_communication(&self, id: &SessionId) -> Result<Box<dyn LedgerScope>, SubagentControlError>;
    /// Stop and compact using the existing communication manager.
    async fn stop_notifications(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<(), trogonai_harness_subagent::communication_manager::Error>;
}

/// The worktree `id`'s control record says the child works in, if any.
///
/// A record that cannot be read names none, which leaves the resume as it
/// always was; the turn that follows reads the same record under its lock and
/// fails there if it is unreadable.
pub(crate) async fn recorded_worktree(
    sessions: &SessionStore,
    id: &SessionId,
) -> Option<trogonai_harness_subagent::ChildWorktree> {
    let mut capability = sessions.open_subagent_control_read_only(id).await.ok()?;
    trogonai_harness_subagent::control_store::Store::new(&mut capability, id.clone())
        .load_optional()
        .await
        .ok()??
        .worktree
}

/// How `id` is resumed, and the worktree it works in when it was isolated.
///
/// An isolated child keeps the worktree its session recorded instead of being
/// moved to its parent's root, which every other resume does.
pub(crate) async fn isolated_resume<'resume>(
    sessions: &SessionStore,
    id: &SessionId,
    resume: &'resume trogonai_harness_session::store_types::ResumeOptions,
) -> (
    std::borrow::Cow<'resume, trogonai_harness_session::store_types::ResumeOptions>,
    Option<trogonai_harness_subagent::ChildWorktree>,
) {
    match recorded_worktree(sessions, id).await {
        Some(worktree) => (
            std::borrow::Cow::Owned(trogonai_harness_session::store_types::ResumeOptions {
                keep_recorded_workspace: true,
                ..resume.clone()
            }),
            Some(worktree),
        ),
        None => (std::borrow::Cow::Borrowed(resume), None),
    }
}

/// Native issuance from the same store used by Manager and the scheduler.
pub struct NativeOrdinaryExecutionPersistence<'a> {
    sessions: &'a SessionStore,
}
impl<'a> NativeOrdinaryExecutionPersistence<'a> {
    /// Bind to the canonical native store.
    #[must_use]
    pub const fn new(sessions: &'a SessionStore) -> Self {
        Self { sessions }
    }
}
struct NativeSessionResource {
    loaded: LoadedWritableSession,
}
impl OrdinarySessionResource for NativeSessionResource {
    fn state(&self) -> &DurableSessionState {
        self.loaded.state()
    }
    fn turn<'a>(
        &'a mut self,
        max_history_turns: usize,
        session: SessionWrite<'a>,
        tracer: Arc<Tracer>,
    ) -> Result<TurnContext<'a>, trogonai_harness_session::runtime::InvalidContextHistoryStart> {
        TurnContext::new(&mut self.loaded, max_history_turns, session, tracer)
    }
}
#[async_trait::async_trait(?Send)]
impl OrdinaryExecutionPersistence for NativeOrdinaryExecutionPersistence<'_> {
    async fn resume(
        &self,
        id: &SessionId,
        access: &ResumeAccess<'_>,
        host: &SessionHost<'_>,
    ) -> Result<Box<dyn OrdinarySessionResource + '_>, WritableResumeError> {
        let (resume, _) = isolated_resume(self.sessions, id, access.resume).await;
        let loaded = self
            .sessions
            .resume_target_for_write(&ResumeTarget::Id(id.clone()), &resume, access.images, access.wait, host)
            .await?;
        Ok(Box::new(NativeSessionResource { loaded }))
    }
    async fn list(&self, host: &SessionHost<'_>) -> Vec<SessionSummary> {
        trogonai_harness_session::listing::list(self.sessions, host).await
    }
    async fn open_subagent_control_read_only(
        &self,
        id: &SessionId,
    ) -> Result<Box<dyn ControlScope + '_>, SubagentControlError> {
        Ok(Box::new(NativeControlScope::read(self.sessions, id).await?))
    }
    async fn open_subagent_control_writable(
        &self,
        id: &SessionId,
    ) -> Result<Box<dyn ControlScope + '_>, SubagentControlError> {
        Ok(Box::new(NativeControlScope::writable(self.sessions, id).await?))
    }
    async fn open_communication(&self, id: &SessionId) -> Result<Box<dyn LedgerScope>, SubagentControlError> {
        Ok(Box::new(NativeLedgerScope::new(
            self.sessions.open_subagent_control_writable(id).await?,
            id.clone(),
        )))
    }
    async fn stop_notifications(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<(), trogonai_harness_subagent::communication_manager::Error> {
        trogonai_harness_subagent::communication_manager::Manager::new(self.sessions)
            .stop_and_compact_notifications(host, id)
            .await
    }
}

#[cfg(test)]
mod tests;
