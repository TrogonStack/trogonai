//! Coherent root-scoped adapter family for the ACP injection seam.
use std::rc::Rc;
use trogonai_harness_acp::subagent_backend::{SubagentBackendFactory, SubagentBackendFamily};
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{ChildSessionStart, RuntimeBackend};
use trogonai_harness_subagent::authority::{
    ResolveError,
    persistence::{AuthorityPersistence, DurableAuthority},
};
use trogonai_harness_types::SessionId;
/// Factory whose imports retain the host embedding's canonical authority.
#[derive(Debug)]
pub struct WasmBackendFactory;
impl SubagentBackendFactory for WasmBackendFactory {
    fn issue(&self, session: &SessionId) -> Option<Rc<dyn SubagentBackendFamily>> {
        Some(Rc::new(WasmBackendFamily {
            parent: session.clone(),
            manager: crate::scheduler_persistence::WasmManagerPersistence::new(session.clone()),
            scheduler: crate::scheduler_persistence::WasmSchedulerPersistence::new(session.clone()),
        }))
    }
}
struct WasmBackendFamily {
    parent: SessionId,
    manager: crate::scheduler_persistence::WasmManagerPersistence,
    scheduler: crate::scheduler_persistence::WasmSchedulerPersistence,
}
struct Authority(SessionId);
#[async_trait::async_trait(?Send)]
impl AuthorityPersistence for Authority {
    async fn load_control(
        &self,
        id: &SessionId,
    ) -> Result<Option<trogonai_harness_subagent::control_store::Record>, ResolveError> {
        crate::authority_persistence::WasmAuthorityPersistence::open(&self.0)
            .await?
            .load_control(id)
            .await
    }
    async fn load_authority(&self, id: &SessionId) -> Result<DurableAuthority, ResolveError> {
        crate::authority_persistence::WasmAuthorityPersistence::open(&self.0)
            .await?
            .load_authority(id)
            .await
    }
}
impl SubagentBackendFamily for WasmBackendFamily {
    fn backend<'a>(&'a self, _: &'a ChildSessionStart) -> RuntimeBackend<'a> {
        RuntimeBackend {
            ordinary: Rc::new(crate::ordinary_persistence::WasmOrdinaryPersistence::new(
                self.parent.clone(),
            )),
            manager: &self.manager,
            scheduler: &self.scheduler,
            authority: Box::new(Authority(self.parent.clone())),
            reservations: Box::new(crate::scheduler_persistence::WasmSchedulerPersistence::new(
                self.parent.clone(),
            )),
            startup: Box::new(crate::session_writer::WasmChildStartup::new(self.parent.clone())),
            managed: Box::new(crate::managed_persistence::WasmManagedPersistence::new(
                self.parent.clone(),
            )),
            // A component has no checkout of its own, so it never isolates.
            workspace_root: None,
        }
    }
}
