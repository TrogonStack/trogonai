//! Manager capability issuance from one canonical session backend.
use crate::scheduler_persistence::{NativeSchedulerPersistence, SchedulerTransaction};
use trogonai_harness_session::{
    store::SessionStore,
    subagent_control::{SubagentBootstrapError, SubagentBootstrapMetadata, SubagentControlError},
    writable::SessionHost,
};
use trogonai_harness_types::SessionId;
/// Typed failure during scope issuance or canonical locking.
#[derive(Debug, thiserror::Error)]
pub enum ScopeError {
    /// Session validation failed.
    #[error(transparent)]
    Open(#[from] SubagentControlError),
    /// Canonical control locking failed.
    #[error(transparent)]
    Lock(#[from] crate::control_store::LockError),
}
impl From<ScopeError> for crate::manager::FailureCode {
    fn from(error: ScopeError) -> Self {
        match error {
            ScopeError::Open(e) => e.into(),
            ScopeError::Lock(e) => e.into(),
        }
    }
}
/// One local issuer family. All scopes must address the same canonical backend.
/// Read scopes grant no mutation authority; locked scopes retain the canonical
/// control lock until dropped. Implementations preserve fresh reads and typed errors.
#[async_trait::async_trait(?Send)]
pub trait ManagerPersistence: crate::relationship_persistence::RelationshipPersistence {
    /// Validate and issue a read scope.
    async fn read(&self, id: &SessionId) -> Result<Box<dyn SchedulerTransaction + '_>, SubagentControlError>;
    /// Validate and issue a locked mutation scope.
    async fn lock(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + '_>, ScopeError>;
    /// Load validated bootstrap metadata.
    async fn bootstrap(&self, id: &SessionId) -> Result<SubagentBootstrapMetadata, SubagentBootstrapError>;
    /// Invalidate the canonical resumable listing.
    async fn invalidate(
        &self,
        host: &SessionHost<'_>,
    ) -> Result<(), trogonai_harness_session::listing::IndexWriteError>;
    /// Read history through the session backend.
    async fn history(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<trogonai_harness_session::HistoryPage, trogonai_harness_session::history_page::LoadHistoryPageError>;
}
#[async_trait::async_trait(?Send)]
impl ManagerPersistence for SessionStore {
    async fn read(&self, id: &SessionId) -> Result<Box<dyn SchedulerTransaction + '_>, SubagentControlError> {
        Ok(Box::new(
            crate::scheduler_persistence::NativeSchedulerTransaction::read(self, id).await?,
        ))
    }
    async fn lock(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
    ) -> Result<Box<dyn SchedulerTransaction + '_>, ScopeError> {
        Ok(Box::new(
            NativeSchedulerPersistence::new(self).open(id).await?.lock(host).await?,
        ))
    }
    async fn bootstrap(&self, id: &SessionId) -> Result<SubagentBootstrapMetadata, SubagentBootstrapError> {
        self.load_subagent_bootstrap_metadata(id).await
    }
    async fn invalidate(
        &self,
        host: &SessionHost<'_>,
    ) -> Result<(), trogonai_harness_session::listing::IndexWriteError> {
        trogonai_harness_session::listing::invalidate_index(self, host).await
    }
    async fn history(
        &self,
        host: &SessionHost<'_>,
        id: &SessionId,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<trogonai_harness_session::HistoryPage, trogonai_harness_session::history_page::LoadHistoryPageError>
    {
        trogonai_harness_session::load_history_page(self, id, cursor, limit, host).await
    }
}
