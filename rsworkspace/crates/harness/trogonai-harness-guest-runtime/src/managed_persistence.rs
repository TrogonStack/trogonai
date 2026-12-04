//! Managed execution over host-owned durable resources and the local child runner.
use trogonai_harness_acp::wasm_sessions::WasmSessionStore;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::managed::{
    ManagedChildRequest, ManagedChildStart, ManagedExecutionPersistence, ManagedRuntimeError, ManagedServices,
    run_with_resource,
};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::{
    AdmissionSnapshot,
    child_state::DelegatedQueuedMessage,
    execution::{recovery::RunOutcome, services::ServiceError},
    managed_owner::ManagedTurnContext,
    scheduler_persistence::ManagedRecords,
};
use trogonai_harness_types::SessionId;

/// One managed issuer bound to the same root as the ordinary scheduler.
pub struct WasmManagedPersistence {
    parent: SessionId,
}
impl WasmManagedPersistence {
    /// Bind to the authorized root.
    pub fn new(parent: SessionId) -> Self {
        Self { parent }
    }
}
#[async_trait::async_trait(?Send)]
impl ManagedExecutionPersistence for WasmManagedPersistence {
    async fn open_records(&self, parent: &SessionId) -> Result<Box<dyn ManagedRecords>, ManagedRuntimeError> {
        if parent != &self.parent {
            return Err(ManagedRuntimeError::StateUnavailable);
        }
        Ok(Box::new(
            crate::scheduler_persistence::WasmSchedulerPersistence::new(self.parent.clone())
                .scope(parent, true)
                .await
                .map_err(|_| ManagedRuntimeError::StateUnavailable)?,
        ))
    }
    async fn ensure_child(&self, _: &SessionHost<'_>, input: ManagedChildStart<'_>) -> Result<(), ManagedRuntimeError> {
        // The request cannot carry a worktree across the transport, so an
        // isolated child is refused rather than started in its parent's root.
        if input.root_id != &self.parent || input.worktree.is_some() {
            return Err(ManagedRuntimeError::StateUnavailable);
        }
        let request = ManagedChildRequest {
            parent: input.root_id.clone(),
            child: input.child_id.clone(),
            work: input.work_id.to_owned(),
            defaults: input.defaults.clone(),
            request: input.request.clone(),
            permission_mode: input.permission_mode,
            timestamp: input.timestamp_ms,
        };
        let bytes = serde_json::to_vec(&request).map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        crate::bindings::trogonstack::trogonai::session_writers::ensure_managed(self.parent.as_str().to_owned(), bytes)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)
    }
    async fn run(
        &self,
        services: &ManagedServices<'_>,
        ctx: &mut ManagedTurnContext,
        message: DelegatedQueuedMessage,
        admission: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError> {
        let scheduler = crate::scheduler_persistence::WasmSchedulerPersistence::new(self.parent.clone());
        let control = scheduler
            .scope(&ctx.child_id, true)
            .await
            .map_err(|_| ServiceError::ProviderFailed)?;
        let ledger = scheduler
            .scope(&ctx.child_id, true)
            .await
            .map_err(|_| ServiceError::ProviderFailed)?;
        let communication = scheduler
            .scope(&ctx.child_id, true)
            .await
            .map_err(|_| ServiceError::ProviderFailed)?;
        let mut resource = crate::session_writer::WasmOrdinarySessionResource::open(
            &self.parent,
            &ctx.child_id,
            Box::new(control),
            Box::new(ledger),
        )
        .await
        .map_err(|_| ServiceError::ProviderFailed)?;
        run_with_resource(
            &mut resource,
            Box::new(communication),
            services,
            ctx,
            message,
            admission,
        )
        .await
    }
    async fn result_text(&self, _: &SessionHost<'_>, child: &SessionId, work: &str) -> Option<String> {
        // Validate tree authority before reading the canonical committed state.
        crate::scheduler_persistence::WasmSchedulerPersistence::new(self.parent.clone())
            .scope(child, false)
            .await
            .ok()?;
        let loaded = crate::WitSessionStore::default().load(child).await.ok()??;
        trogonai_harness_subagent::tool_host::managed::assistant_text_for_work(loaded.state.history.turns(), work)
            .map(str::to_owned)
    }
}
