//! Durable operations used by an ordinary child turn.
use async_trait::async_trait;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::{
    durable_state::DurableSessionState,
    loaded_writable::{LoadedWritableError, LoadedWritableSession, SessionUpdate},
    writable::{ChildCapabilityUnavailable, ChildCapabilityUnavailableError},
};
use trogonai_harness_subagent::scheduler_persistence::{ControlScope, LedgerScope};
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};

/// A durable turn write failure.
#[derive(Debug, thiserror::Error)]
pub enum TurnWriteError {
    /// A native writer refused the operation.
    #[error(transparent)]
    Native(#[from] LoadedWritableError),
    /// The durable revision changed.
    #[error("session revision conflict")]
    Conflict,
    /// The result of a durable write is unavailable.
    #[error("session persistence unavailable; reload before retrying")]
    Unavailable,
    /// The proposed state is invalid.
    #[error("invalid session update")]
    Invalid,
}

/// The persistence boundary of one ordinary turn.
#[async_trait(?Send)]
pub trait TurnWriter {
    /// Last acknowledged durable state.
    fn state(&self) -> &DurableSessionState;
    /// Prepare externalized results before appending history.
    async fn prepare_history_turn_for_commit(&mut self, turn: &mut HistoryTurn) -> Result<(), TurnWriteError>;
    /// Commit history, recovery, preferences, or a usage receipt.
    async fn append_event(
        &mut self,
        update: SessionUpdate,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<(), TurnWriteError>;
    /// Commit a context checkpoint and retained prefix.
    async fn commit_context_compaction(
        &mut self,
        summary: CompactedSummaryHistoryTurn,
        prefix: Option<AssistantHistoryTurn>,
        cut: Option<ContextHistoryCut>,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<(), TurnWriteError>;
    /// Native convenience scope. Injected writers must receive explicit scopes.
    fn native_control(&mut self) -> Result<Box<dyn ControlScope + '_>, ChildCapabilityUnavailable> {
        Err(ChildCapabilityUnavailableError)
    }
    /// Native convenience ledger. Injected writers must receive explicit scopes.
    fn native_ledger(&mut self) -> Result<Box<dyn LedgerScope + '_>, ChildCapabilityUnavailable> {
        Err(ChildCapabilityUnavailableError)
    }
}

#[async_trait(?Send)]
impl TurnWriter for LoadedWritableSession {
    fn state(&self) -> &DurableSessionState {
        self.state()
    }
    async fn prepare_history_turn_for_commit(&mut self, turn: &mut HistoryTurn) -> Result<(), TurnWriteError> {
        Ok(self.prepare_history_turn_for_commit(turn).await?)
    }
    async fn append_event(
        &mut self,
        update: SessionUpdate,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<(), TurnWriteError> {
        self.append_event(update, timestamp_ms, tracer).await?;
        Ok(())
    }
    async fn commit_context_compaction(
        &mut self,
        summary: CompactedSummaryHistoryTurn,
        prefix: Option<AssistantHistoryTurn>,
        cut: Option<ContextHistoryCut>,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<(), TurnWriteError> {
        self.commit_context_compaction(summary, prefix, cut, timestamp_ms, tracer)
            .await?;
        Ok(())
    }
    fn native_control(&mut self) -> Result<Box<dyn ControlScope + '_>, ChildCapabilityUnavailable> {
        let id = self.state().id.clone();
        Ok(Box::new(trogonai_harness_subagent::control_store::Store::new(
            self.child_capability()?,
            id,
        )))
    }
    fn native_ledger(&mut self) -> Result<Box<dyn LedgerScope + '_>, ChildCapabilityUnavailable> {
        let id = self.state().id.clone();
        Ok(Box::new(trogonai_harness_subagent::communication_store::Store::new(
            self.child_capability()?,
            id,
        )))
    }
}
