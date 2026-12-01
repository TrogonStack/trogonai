//! Ordinary issuance from the same host-owned writer and scheduler resources.
use crate::bindings::trogonstack::trogonai::{session_store::SessionError, session_writers};
use crate::scheduler_persistence::{WasmSchedulerPersistence, WeakTransaction};
use std::cell::RefCell;
use std::collections::BTreeMap;
use trogonai_harness_agent::subagent_execution::owner::{
    ResumeAccess,
    persistence::{OrdinaryExecutionPersistence, OrdinarySessionResource},
};
use trogonai_harness_session::{
    resume::WritableResumeError, store_types::SessionSummary, subagent_control::SubagentControlError,
    writable::SessionHost,
};
use trogonai_harness_subagent::scheduler_persistence::{ControlScope, LedgerScope};
use trogonai_harness_types::SessionId;
/// Root-scoped ordinary issuer.
pub struct WasmOrdinaryPersistence {
    parent: SessionId,
    scopes: RefCell<BTreeMap<SessionId, WeakTransaction>>,
}
impl WasmOrdinaryPersistence {
    /// Bind all subsequent resources to one root.
    pub fn new(parent: SessionId) -> Self {
        Self {
            parent,
            scopes: RefCell::new(BTreeMap::new()),
        }
    }
    async fn list_pages(
        &self,
    ) -> Result<Vec<SessionSummary>, crate::bindings::trogonstack::trogonai::session_store::SessionError> {
        let mut cursor = None;
        let mut summaries = Vec::new();
        loop {
            let page = session_writers::list_summaries(self.parent.as_str().to_owned(), cursor.clone(), 32).await?;
            if page.records.len() > 256 * 1024 {
                return Err(SessionError::TooLarge);
            }
            let records: Vec<SessionSummary> =
                serde_json::from_slice(&page.records).map_err(|_| SessionError::InvalidRecord)?;
            if records.len() > 32 {
                return Err(SessionError::InvalidRecord);
            }
            summaries.extend(records);
            match page.next {
                Some(next) => {
                    if cursor
                        .as_ref()
                        .is_some_and(|previous: &session_writers::SummaryCursor| {
                            (next.updated_at_ms, next.id.as_str()) >= (previous.updated_at_ms, previous.id.as_str())
                        })
                    {
                        return Err(SessionError::InvalidRecord);
                    }
                    cursor = Some(next);
                }
                None => return Ok(summaries),
            }
        }
    }

    async fn scope(
        &self,
        id: &SessionId,
        writable: bool,
    ) -> Result<crate::scheduler_persistence::WasmTransaction, SubagentControlError> {
        if writable && let Some(scope) = self.scopes.borrow().get(id).and_then(WeakTransaction::upgrade) {
            return Ok(scope);
        }
        let scope = WasmSchedulerPersistence::new(self.parent.clone())
            .scope(id, writable)
            .await
            .map_err(|_| SubagentControlError::Open(trogonai_harness_session::log::SessionOpenError::NotFound))?;
        if writable {
            let mut scopes = self.scopes.borrow_mut();
            scopes.retain(|_, scope| scope.upgrade().is_some());
            scopes.insert(id.clone(), scope.downgrade());
        }
        Ok(scope)
    }
}
#[async_trait::async_trait(?Send)]
impl OrdinaryExecutionPersistence for WasmOrdinaryPersistence {
    async fn resume(
        &self,
        id: &SessionId,
        _: &ResumeAccess<'_>,
        _: &SessionHost<'_>,
    ) -> Result<Box<dyn OrdinarySessionResource + '_>, WritableResumeError> {
        let control = self
            .scope(id, true)
            .await
            .map_err(|_| WritableResumeError::AuthorityBoundaryUnavailable)?;
        let ledger = self
            .scope(id, true)
            .await
            .map_err(|_| WritableResumeError::AuthorityBoundaryUnavailable)?;
        Ok(Box::new(
            crate::session_writer::WasmOrdinarySessionResource::open(
                &self.parent,
                id,
                Box::new(control),
                Box::new(ledger),
            )
            .await
            .map_err(|_| WritableResumeError::AuthorityBoundaryUnavailable)?,
        ))
    }
    async fn list(&self, _: &SessionHost<'_>) -> Vec<SessionSummary> {
        self.list_pages()
            .await
            .expect("canonical child recovery listing unavailable")
    }

    async fn open_subagent_control_read_only(
        &self,
        id: &SessionId,
    ) -> Result<Box<dyn ControlScope + '_>, SubagentControlError> {
        Ok(Box::new(self.scope(id, false).await?))
    }
    async fn open_subagent_control_writable(
        &self,
        id: &SessionId,
    ) -> Result<Box<dyn ControlScope + '_>, SubagentControlError> {
        Ok(Box::new(self.scope(id, true).await?))
    }
    async fn open_communication(&self, id: &SessionId) -> Result<Box<dyn LedgerScope>, SubagentControlError> {
        Ok(Box::new(self.scope(id, true).await?))
    }
    async fn stop_notifications(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<(), trogonai_harness_subagent::communication_manager::Error> {
        trogonai_harness_subagent::communication_manager::Manager::with_persistence(&WasmSchedulerPersistence::new(
            self.parent.clone(),
        ))
        .stop_and_compact_notifications(host, id)
        .await
    }
}
