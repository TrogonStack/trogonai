//! Host-issued relationship index operations over one canonical backend.
use crate::paging::PageLimit;
use crate::relationship_index::*;
use trogonai_harness_session::{store::SessionStore, writable::SessionHost};
use trogonai_harness_types::{SessionId, SubagentId};

/// A parent-scoped relationship index retaining native cursor and recovery semantics.
#[async_trait::async_trait(?Send)]
pub trait RelationshipRecords {
    /// Perform `ensure_child` within the issued parent scope.
    async fn ensure_child(&self, child_id: &SubagentId, host: &SessionHost<'_>) -> Result<EnsureResult, IndexError>;
    /// Perform `remove_child` within the issued parent scope.
    async fn remove_child(&self, child_id: &SubagentId, host: &SessionHost<'_>) -> Result<bool, IndexError>;
    /// Perform `bump_generation` within the issued parent scope.
    async fn bump_generation(&self, host: &SessionHost<'_>) -> Result<u64, IndexError>;
    /// Perform `recover_for_query` within the issued parent scope.
    async fn recover_for_query(&self, host: &SessionHost<'_>) -> Result<(), IndexError>;
    /// Perform `repair_for_query` within the issued parent scope.
    async fn repair_for_query(&self, host: &SessionHost<'_>) -> Result<(), IndexError>;
    /// Perform `page` within the issued parent scope.
    async fn page(
        &self,
        cursor: Option<Cursor>,
        limit: PageLimit,
        scan: ScanLimit,
    ) -> Result<CandidatePage, IndexError>;
    /// Perform `state` within the issued parent scope.
    async fn state(&self) -> Result<State, IndexError>;
    /// Perform `candidate_at` within the issued parent scope.
    async fn candidate_at(&self, expected_generation: u64, slot_index: u64) -> Result<Option<Candidate>, IndexError>;
    /// Perform `lookup_slot` within the issued parent scope.
    async fn lookup_slot(&self, child_id: &SubagentId) -> Result<Option<LookupResult>, IndexError>;
    /// Perform `migrate_legacy_page` within the issued parent scope.
    async fn migrate_legacy_page(&self, host: &SessionHost<'_>) -> Result<MigrationStats, IndexError>;
    /// Perform `delivery_page` within the issued parent scope.
    async fn delivery_page(&self, limit: PageLimit, scan: ScanLimit) -> Result<CandidatePage, IndexError>;
    /// Perform `advance_delivery` within the issued parent scope.
    async fn advance_delivery(
        &self,
        expected_start: u64,
        next_offset: u64,
        host: &SessionHost<'_>,
    ) -> Result<(), IndexError>;
}
#[async_trait::async_trait(?Send)]
impl RelationshipRecords for RelationshipIndex<'_> {
    async fn ensure_child(&self, child_id: &SubagentId, host: &SessionHost<'_>) -> Result<EnsureResult, IndexError> {
        self.ensure_child(child_id, host).await
    }
    async fn remove_child(&self, child_id: &SubagentId, host: &SessionHost<'_>) -> Result<bool, IndexError> {
        self.remove_child(child_id, host).await
    }
    async fn bump_generation(&self, host: &SessionHost<'_>) -> Result<u64, IndexError> {
        self.bump_generation(host).await
    }
    async fn recover_for_query(&self, host: &SessionHost<'_>) -> Result<(), IndexError> {
        self.recover_for_query(host).await
    }
    async fn repair_for_query(&self, host: &SessionHost<'_>) -> Result<(), IndexError> {
        self.repair_for_query(host).await
    }
    async fn page(
        &self,
        cursor: Option<Cursor>,
        limit: PageLimit,
        scan: ScanLimit,
    ) -> Result<CandidatePage, IndexError> {
        self.page(cursor, limit, scan).await
    }
    async fn state(&self) -> Result<State, IndexError> {
        self.state().await
    }
    async fn candidate_at(&self, expected_generation: u64, slot_index: u64) -> Result<Option<Candidate>, IndexError> {
        self.candidate_at(expected_generation, slot_index).await
    }
    async fn lookup_slot(&self, child_id: &SubagentId) -> Result<Option<LookupResult>, IndexError> {
        self.lookup_slot(child_id).await
    }
    async fn migrate_legacy_page(&self, host: &SessionHost<'_>) -> Result<MigrationStats, IndexError> {
        self.migrate_legacy_page(host).await
    }
    async fn delivery_page(&self, limit: PageLimit, scan: ScanLimit) -> Result<CandidatePage, IndexError> {
        self.delivery_page(limit, scan).await
    }
    async fn advance_delivery(
        &self,
        expected_start: u64,
        next_offset: u64,
        host: &SessionHost<'_>,
    ) -> Result<(), IndexError> {
        self.advance_delivery(expected_start, next_offset, host).await
    }
}
/// Issues typed parent scopes without exposing storage paths.
pub trait RelationshipPersistence {
    /// Open a scope whose operations validate the parent on the canonical backend.
    fn relationships<'a>(&'a self, parent: &'a SessionId) -> Box<dyn RelationshipRecords + 'a>;
}
impl RelationshipPersistence for SessionStore {
    fn relationships<'a>(&'a self, parent: &'a SessionId) -> Box<dyn RelationshipRecords + 'a> {
        Box::new(RelationshipIndex::new(self, parent))
    }
}
