//! Guest ordinary writer over an owned host writer resource.
use crate::bindings::trogonstack::trogonai::session_store::SessionError;
use std::sync::Arc;
use trogonai_harness_acp::{
    active_session::WasmSession,
    wasm_sessions::{StoreError, WasmSessionStore, WasmTurnWriter},
};
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::ChildStartupOutcome;
use trogonai_harness_agent::subagent_execution::{
    owner::persistence::OrdinarySessionResource,
    turn_context::{
        SessionWrite, TurnContext,
        writer::{TurnWriteError, TurnWriter},
    },
};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::{durable_state::DurableSessionState, loaded_writable::SessionUpdate};
use trogonai_harness_session::{start::StartError, writable::SessionStartError};
use trogonai_harness_subagent::ChildIsolation;
use trogonai_harness_subagent::scheduler_persistence::{ControlScope, LedgerScope};
use trogonai_harness_types::history::ContextHistoryCut;
use trogonai_harness_types::{
    SessionId,
    history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, HistoryTurn},
};

/// A writer and the control/ledger resources issued for its ordinary runner.
pub struct WasmOrdinarySessionResource {
    writer: PortableWriter<crate::WitSessionStore>,
    control: Box<dyn ControlScope>,
    ledger: Box<dyn LedgerScope>,
}
impl WasmOrdinarySessionResource {
    /// Acquire canonical writer ownership and replay its acknowledged state.
    pub async fn open(
        parent: &SessionId,
        id: &SessionId,
        control: Box<dyn ControlScope>,
        ledger: Box<dyn LedgerScope>,
    ) -> Result<Self, StoreError> {
        if id == parent {
            return Err(StoreError::InvalidSessionId);
        }
        let resource = crate::bindings::trogonstack::trogonai::session_writers::open(
            parent.as_str().to_owned(),
            id.as_str().to_owned(),
        )
        .await
        .map_err(crate::map_session_error)?;
        let store = crate::WitSessionStore {
            writer: Some(std::rc::Rc::new(resource)),
            ..Default::default()
        };
        let loaded = store.load(id).await?.ok_or(StoreError::Unavailable)?;
        Ok(Self {
            writer: PortableWriter {
                session: WasmSession {
                    state: loaded.state,
                    revision: Some(loaded.revision),
                },
                store,
                failed: false,
            },
            control,
            ledger,
        })
    }
}
impl OrdinarySessionResource for WasmOrdinarySessionResource {
    fn state(&self) -> &DurableSessionState {
        &self.writer.session.state
    }
    fn turn<'a>(
        &'a mut self,
        max_history_turns: usize,
        session: SessionWrite<'a>,
        tracer: Arc<Tracer>,
    ) -> Result<TurnContext<'a>, trogonai_harness_session::runtime::InvalidContextHistoryStart> {
        TurnContext::with_writer(
            &mut self.writer,
            max_history_turns,
            session,
            tracer,
            Box::new(&mut *self.control),
            Box::new(&mut *self.ledger),
        )
    }
}
struct PortableWriter<S> {
    session: WasmSession,
    store: S,
    // Dropping a pending host commit loses the acknowledgement, so this writer must stay fenced.
    failed: bool,
}
#[async_trait::async_trait(?Send)]
impl<S: WasmSessionStore> TurnWriter for PortableWriter<S> {
    fn state(&self) -> &DurableSessionState {
        &self.session.state
    }
    async fn prepare_history_turn_for_commit(&mut self, turn: &mut HistoryTurn) -> Result<(), TurnWriteError> {
        if self.failed {
            return Err(TurnWriteError::Unavailable);
        }
        WasmTurnWriter::new(&mut self.session, &self.store)
            .prepare_history_turn_for_commit(turn)
            .await
    }
    async fn append_event(
        &mut self,
        update: SessionUpdate,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<(), TurnWriteError> {
        if self.failed {
            return Err(TurnWriteError::Unavailable);
        }
        self.failed = true;
        let result = WasmTurnWriter::new(&mut self.session, &self.store)
            .append_event(update, timestamp_ms, tracer)
            .await;
        self.failed = result.is_err();
        result
    }
    async fn commit_context_compaction(
        &mut self,
        summary: CompactedSummaryHistoryTurn,
        prefix: Option<AssistantHistoryTurn>,
        cut: Option<ContextHistoryCut>,
        timestamp_ms: i64,
        tracer: &Tracer,
    ) -> Result<(), TurnWriteError> {
        if self.failed {
            return Err(TurnWriteError::Unavailable);
        }
        self.failed = true;
        let result = WasmTurnWriter::new(&mut self.session, &self.store)
            .commit_context_compaction(summary, prefix, cut, timestamp_ms, tracer)
            .await;
        self.failed = result.is_err();
        result
    }
}

/// Startup issued by the same backend as the ordinary writer.
pub struct WasmChildStartup {
    parent: SessionId,
}
impl WasmChildStartup {
    /// Bind startup to the authorized parent.
    pub fn new(parent: SessionId) -> Self {
        Self { parent }
    }
}
struct FreshChild(crate::bindings::trogonstack::trogonai::session_writers::Startup);
#[async_trait::async_trait(?Send)]
impl trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::ChildStartupResource for FreshChild {
    async fn discard_determinate(self: Box<Self>, _host: &trogonai_harness_session::writable::SessionHost<'_>) {
        let _ = self.0.discard().await;
    }
    fn park(self: Box<Self>) {
        self.0.park();
    }
}
#[async_trait::async_trait(?Send)]
impl trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::ChildStartup for WasmChildStartup {
    async fn start(
        &self,
        child_id: SessionId,
        create: &trogonai_harness_subagent::command::CreateCommand,
        _defaults: &trogonai_harness_subagent::tool_host::options::Defaults,
        _timestamp: trogonai_harness_types::UnixMillis,
        _host: &trogonai_harness_session::writable::SessionHost<'_>,
        workspace_root: Option<trogonai_harness_session::WorkspaceRoot>,
    ) -> Result<
        trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::ChildStartupOutcome<'_>,
        trogonai_harness_session::start::StartError,
    > {
        let refused = || {
            trogonai_harness_session::start::StartError::Unavailable(
                trogonai_harness_session::log::SessionOpenError::NotFound,
            )
        };
        // The session writer starts a child only in its parent's root, so a
        // child that was given a worktree is refused rather than started in
        // the checkout it was isolated from.
        if child_id == self.parent
            || create.configuration.isolation != ChildIsolation::Shared
            || workspace_root.is_some()
        {
            return Err(refused());
        }
        let effort = create
            .configuration
            .effort
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| refused())?;
        let resource = crate::bindings::trogonstack::trogonai::session_writers::start(
            self.parent.as_str().to_owned(),
            child_id.as_str().to_owned(),
            create.configuration.model.as_ref().map(|m| m.as_str().to_owned()),
            effort,
        )
        .await
        .map_err(|error| match error {
            SessionError::Failed => StartError::Start(SessionStartError::Indeterminate),
            SessionError::NotFound => refused(),
            _ => StartError::Start(SessionStartError::StoreUnavailable),
        })?;
        Ok(match resource {
            Some(resource) => ChildStartupOutcome::Created(Box::new(FreshChild(resource))),
            None => ChildStartupOutcome::AlreadyExists,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use futures_util::FutureExt;
    use trogonai_harness_acp::wasm_sessions::{SessionEntry, StoredSession};
    use trogonai_harness_session::{WorkspaceRoot, durable_state::DurableSessionPreferences};
    use trogonai_harness_types::{ModelId, UnixMillis};

    struct LostAcknowledgement(Cell<usize>);

    #[async_trait::async_trait(?Send)]
    impl WasmSessionStore for LostAcknowledgement {
        async fn load(&self, _: &SessionId) -> Result<Option<StoredSession>, StoreError> {
            Err(StoreError::Unavailable)
        }

        async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
            assert_eq!(expected, Some("original"));
            assert_eq!(state.id.as_str(), "child");
            self.0.set(self.0.get() + 1);
            std::future::pending().await
        }

        async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
            Err(StoreError::Unavailable)
        }

        async fn remove(&self, _: &SessionId) -> Result<(), StoreError> {
            Err(StoreError::Unavailable)
        }
    }

    #[test]
    fn cancelled_child_commit_fences_the_writer_until_reopen() {
        let state = DurableSessionState::new(
            SessionId::new("child").unwrap(),
            WorkspaceRoot::new("/workspace").unwrap(),
            UnixMillis::new(1),
            DurableSessionPreferences::new(ModelId::new("rust/test1").unwrap()),
        );
        let mut writer = PortableWriter {
            session: WasmSession {
                state,
                revision: Some("original".into()),
            },
            store: LostAcknowledgement(Cell::new(0)),
            failed: false,
        };
        let tracer = Tracer::disabled();
        assert!(
            writer
                .append_event(SessionUpdate::RecoveryCheckpointCleared, 2, &tracer)
                .now_or_never()
                .is_none()
        );
        assert!(matches!(
            writer
                .append_event(SessionUpdate::RecoveryCheckpointCleared, 3, &tracer)
                .now_or_never(),
            Some(Err(TurnWriteError::Unavailable))
        ));
        assert_eq!(writer.store.0.get(), 1);
        assert_eq!(writer.state().updated_at, UnixMillis::new(1));
        assert_eq!(writer.session.revision.as_deref(), Some("original"));
    }
}
