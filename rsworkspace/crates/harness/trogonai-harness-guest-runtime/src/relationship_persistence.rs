//! Guest relationship operations over the canonical host index.
use crate::bindings::trogonstack::trogonai::relationship_records as wit;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::paging::PageLimit;
use trogonai_harness_subagent::relationship_index::*;
use trogonai_harness_subagent::relationship_persistence::RelationshipRecords;
use trogonai_harness_types::{SessionId, SubagentId};
pub(crate) struct WasmRelationships {
    pub parent: SessionId,
    pub target: SessionId,
}
fn error(e: wit::IndexError) -> IndexError {
    match e {
        wit::IndexError::SessionNotFound => IndexError::SessionNotFound,
        wit::IndexError::InvalidCursor => IndexError::InvalidCursor,
        wit::IndexError::StaleCursor => IndexError::StaleCursor,
        wit::IndexError::LockBusy => IndexError::LockBusy,
        wit::IndexError::LockUnsupported => IndexError::LockUnsupported,
        wit::IndexError::Cancelled => IndexError::Cancelled,
        wit::IndexError::InvalidIndex => IndexError::InvalidIndex,
        wit::IndexError::PathUnsafe => IndexError::PathUnsafe,
        wit::IndexError::CommitIndeterminate => IndexError::CommitIndeterminate,
        wit::IndexError::RecoveryRequired => IndexError::RecoveryRequired,
        wit::IndexError::StoreUnavailable => IndexError::StoreUnavailable,
        wit::IndexError::GenerationExhausted => IndexError::GenerationExhausted,
        wit::IndexError::SlotExhausted => IndexError::SlotExhausted,
    }
}
#[async_trait::async_trait(?Send)]
impl RelationshipRecords for WasmRelationships {
    async fn ensure_child(&self, child_id: &SubagentId, _host: &SessionHost<'_>) -> Result<EnsureResult, IndexError> {
        let value = wit::ensure_child(
            self.parent.as_str().to_owned(),
            self.target.as_str().to_owned(),
            child_id.as_str().to_owned(),
        )
        .await
        .map_err(error)?;
        Ok(EnsureResult {
            slot: value.slot,
            generation: value.generation,
            changed: value.changed,
        })
    }
    async fn remove_child(&self, child_id: &SubagentId, _host: &SessionHost<'_>) -> Result<bool, IndexError> {
        let value = wit::remove_child(
            self.parent.as_str().to_owned(),
            self.target.as_str().to_owned(),
            child_id.as_str().to_owned(),
        )
        .await
        .map_err(error)?;
        Ok(value)
    }
    async fn bump_generation(&self, _host: &SessionHost<'_>) -> Result<u64, IndexError> {
        let value = wit::bump_generation(self.parent.as_str().to_owned(), self.target.as_str().to_owned())
            .await
            .map_err(error)?;
        Ok(value)
    }
    async fn recover_for_query(&self, _host: &SessionHost<'_>) -> Result<(), IndexError> {
        wit::recover_for_query(self.parent.as_str().to_owned(), self.target.as_str().to_owned())
            .await
            .map_err(error)?;
        Ok(())
    }
    async fn repair_for_query(&self, _host: &SessionHost<'_>) -> Result<(), IndexError> {
        wit::repair_for_query(self.parent.as_str().to_owned(), self.target.as_str().to_owned())
            .await
            .map_err(error)?;
        Ok(())
    }
    async fn page(
        &self,
        cursor: Option<Cursor>,
        limit: PageLimit,
        scan: ScanLimit,
    ) -> Result<CandidatePage, IndexError> {
        let value = wit::page(
            self.parent.as_str().to_owned(),
            self.target.as_str().to_owned(),
            cursor.map(|c| wit::Cursor {
                generation: c.generation,
                offset: c.offset,
            }),
            limit.get() as u32,
            scan.get() as u32,
        )
        .await
        .map_err(error)?;
        Ok(CandidatePage {
            generation: value.generation,
            start_offset: value.start_offset,
            next_offset: value.next_offset,
            high_watermark: value.high_watermark,
            candidates: value
                .candidates
                .into_iter()
                .map(|c| {
                    Ok(Candidate {
                        child_id: SubagentId::new(c.child_id).map_err(|_| IndexError::InvalidIndex)?,
                        slot: c.slot,
                    })
                })
                .collect::<Result<_, IndexError>>()?,
            slots_read: value.slots_read as usize,
            has_more: value.has_more,
        })
    }
    async fn state(&self) -> Result<State, IndexError> {
        let value = wit::state(self.parent.as_str().to_owned(), self.target.as_str().to_owned())
            .await
            .map_err(error)?;
        Ok(State {
            generation: value.generation,
            high_watermark: value.high_watermark,
        })
    }
    async fn candidate_at(&self, expected_generation: u64, slot_index: u64) -> Result<Option<Candidate>, IndexError> {
        let value = wit::candidate_at(
            self.parent.as_str().to_owned(),
            self.target.as_str().to_owned(),
            expected_generation,
            slot_index,
        )
        .await
        .map_err(error)?;
        Ok(value
            .map(|v| {
                Ok(Candidate {
                    child_id: SubagentId::new(v.child_id).map_err(|_| IndexError::InvalidIndex)?,
                    slot: v.slot,
                })
            })
            .transpose()?)
    }
    async fn lookup_slot(&self, child_id: &SubagentId) -> Result<Option<LookupResult>, IndexError> {
        let value = wit::lookup_slot(
            self.parent.as_str().to_owned(),
            self.target.as_str().to_owned(),
            child_id.as_str().to_owned(),
        )
        .await
        .map_err(error)?;
        Ok(value
            .map(|v| {
                Ok(LookupResult {
                    generation: v.generation,
                    slot: v.slot,
                })
            })
            .transpose()?)
    }
    async fn migrate_legacy_page(&self, _host: &SessionHost<'_>) -> Result<MigrationStats, IndexError> {
        let value = wit::migrate_legacy_page(self.parent.as_str().to_owned(), self.target.as_str().to_owned())
            .await
            .map_err(error)?;
        Ok(MigrationStats {
            candidate_reads: value.candidate_reads as usize,
            indexed_edges: value.indexed_edges as usize,
        })
    }
    async fn delivery_page(&self, limit: PageLimit, scan: ScanLimit) -> Result<CandidatePage, IndexError> {
        let value = wit::delivery_page(
            self.parent.as_str().to_owned(),
            self.target.as_str().to_owned(),
            limit.get() as u32,
            scan.get() as u32,
        )
        .await
        .map_err(error)?;
        Ok(CandidatePage {
            generation: value.generation,
            start_offset: value.start_offset,
            next_offset: value.next_offset,
            high_watermark: value.high_watermark,
            candidates: value
                .candidates
                .into_iter()
                .map(|c| {
                    Ok(Candidate {
                        child_id: SubagentId::new(c.child_id).map_err(|_| IndexError::InvalidIndex)?,
                        slot: c.slot,
                    })
                })
                .collect::<Result<_, IndexError>>()?,
            slots_read: value.slots_read as usize,
            has_more: value.has_more,
        })
    }
    async fn advance_delivery(
        &self,
        expected_start: u64,
        next_offset: u64,
        _host: &SessionHost<'_>,
    ) -> Result<(), IndexError> {
        wit::advance_delivery(
            self.parent.as_str().to_owned(),
            self.target.as_str().to_owned(),
            expected_start,
            next_offset,
        )
        .await
        .map_err(error)?;
        Ok(())
    }
}
