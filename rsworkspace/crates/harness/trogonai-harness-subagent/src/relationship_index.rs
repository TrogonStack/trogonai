//! Which children a session has, kept beside the session rather than inside it.
//!
//! A parent's children are not a list in its record: a list would have to be
//! rewritten whole every time a child arrives, and two managers arriving at
//! once would each write the list the other did not see. What is kept instead
//! is a slot table paged onto disk, one small file per sixty-four children,
//! with a header naming the free list and one tiny file per child pointing at
//! the slot it sits in.
//!
//! Every edit is written down before it is done. The header names the slot
//! being taken or given back and the child it is about, and only then are the
//! page and the pointer file written; whoever opens the index next finishes
//! whatever the last writer had started. That is why almost everything here
//! begins by loading the header and replaying it: an index is never read in the
//! middle of an edit, only before or after one.
//!
//! Readers take no lock. They read the header, read what they came for, and
//! read the header again: a header that changed underneath means the slot
//! numbers they were reading may since have come to mean something else, and
//! the read is refused rather than answered from two runs at once.

use std::time::Duration;

use trogonai_harness_session::child_store::{
    ChildStoreError, ManagedChildKind, ManagedName, SUBAGENT_RELATIONSHIP_INDEX_FILE, SessionChildCapability,
};
use trogonai_harness_session::listing::relationship_migration_candidates;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::relationship_index::{
    Header, MAX_HEADER_BYTES, MAX_PAGE_BYTES, NO_SLOT, PAGE_SLOTS, Page, Pending, PendingKind, Slot, page_file_name,
};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::summary_index::MigrationCursor;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::{SessionId, SubagentId};

use crate::control_store;
use crate::manager::as_child;
use crate::paging::PageLimit;
use crate::validation::ValidationError;

mod constants;

pub use constants::MAX_CANDIDATE_READS;
use constants::{
    LEGACY_LOOKUP_SCHEMA_VERSION, LOCK_DEADLINE, LOCK_FILE, LOOKUP_MAGIC, LOOKUP_SCHEMA_VERSION, MAX_LOOKUP_BYTES,
};

/// What the relationship index could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IndexError {
    /// There is no such session, or it is not one anybody may read.
    #[error("there is no session by that name")]
    SessionNotFound,
    /// That is not a place in this index.
    #[error("that is not a place in this session's relationship index")]
    InvalidCursor,
    /// The index was rewritten since the cursor was handed out.
    #[error("this session's relationship index was rewritten since that cursor was given out")]
    StaleCursor,
    /// Somebody else held the lock when the wait ran out.
    #[error("another process is writing this session's relationship index")]
    LockBusy,
    /// This host cannot promise a writer is alone with the index.
    #[error("this host cannot lock a session's relationship index")]
    LockUnsupported,
    /// The caller stopped waiting for the lock.
    #[error("the wait for this session's relationship index was called off")]
    Cancelled,
    /// What is filed as the index is not one.
    #[error("what is filed as this session's relationship index is not one")]
    InvalidIndex,
    /// Something on the way is not the runtime's to follow.
    #[error("this session's relationship index is not reachable by a path trogonai will follow")]
    PathUnsafe,
    /// The write landed or did not, and which cannot be told from here.
    #[error("this session's relationship index may or may not have been written")]
    CommitIndeterminate,
    /// The index has to be repaired before it will answer, and nothing here may
    /// repair it.
    #[error("this session's relationship index has to be repaired before it answers")]
    RecoveryRequired,
    /// The store would not answer.
    #[error("this session's relationship index could not be reached")]
    StoreUnavailable,
    /// There is no next generation to give.
    #[error("this session's relationship index has run out of generations to give")]
    GenerationExhausted,
    /// There is no next slot to give.
    #[error("this session has as many children as its relationship index will hold")]
    SlotExhausted,
}

/// What a hold on the index could not be given for.
fn map_open(error: SubagentControlError) -> IndexError {
    match error {
        SubagentControlError::Open(SessionOpenError::NotFound) | SubagentControlError::Candidate(_) => {
            IndexError::SessionNotFound
        }
        SubagentControlError::Open(SessionOpenError::PathUnsafe | SessionOpenError::PermissionsUnsupported) => {
            IndexError::PathUnsafe
        }
        SubagentControlError::ChildStore(error) => map_child(error),
        SubagentControlError::Open(_) | SubagentControlError::StoreUnavailable => IndexError::StoreUnavailable,
    }
}

/// What the branch the index lives in refused.
fn map_child(error: ChildStoreError) -> IndexError {
    match error {
        ChildStoreError::PathUnsafe | ChildStoreError::PermissionsUnsupported => IndexError::PathUnsafe,
        ChildStoreError::CommitIndeterminate => IndexError::CommitIndeterminate,
        ChildStoreError::LockBusy => IndexError::LockBusy,
        ChildStoreError::LockUnsupported => IndexError::LockUnsupported,
        ChildStoreError::LockCancelled => IndexError::Cancelled,
        _ => IndexError::StoreUnavailable,
    }
}

/// How many slots one call may read.
///
/// The check is here instead, so a walk has no refusal of its own to report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScanLimit(usize);

impl ScanLimit {
    /// The largest budget one call may be given.
    pub const MAX: Self = Self(MAX_CANDIDATE_READS);

    /// The budget, if a walk could be given that budget.
    ///
    /// # Errors
    pub const fn new(requested: usize) -> Result<Self, ValidationError> {
        if requested == 0 || requested > MAX_CANDIDATE_READS {
            Err(ValidationError::InvalidCursor)
        } else {
            Ok(Self(requested))
        }
    }

    /// The budget as a number.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

/// Where a child's slot is recorded, so it is found without a walk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Lookup {
    /// Which run of the storage layout the slot number counts within.
    storage_epoch: u64,
    /// Which slot the child sits in.
    slot: u64,
    /// What the free list's head was when the slot was taken.
    prior_free_next: u64,
    /// Which child this is about.
    child_id: SubagentId,
}

/// One child of a parent, and where it sits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Which child.
    pub child_id: SubagentId,
    /// The slot it sits in.
    pub slot: u64,
}

/// One pass over a parent's slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidatePage {
    /// The generation the slots were read at.
    pub generation: u64,
    /// The slot the pass started at.
    pub start_offset: u64,
    /// The slot the next pass starts at.
    pub next_offset: u64,
    /// One past the highest slot ever allocated.
    pub high_watermark: u64,
    /// The children found, in slot order.
    pub candidates: Vec<Candidate>,
    /// How much of the budget the pass spent.
    pub slots_read: usize,
    /// Whether there are slots past this pass.
    pub has_more: bool,
}

/// What came of making sure a child is in the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnsureResult {
    /// The slot the child sits in.
    pub slot: u64,
    /// The generation the index is at now.
    pub generation: u64,
    /// Whether the child was not there before.
    pub changed: bool,
}

/// The slot a new child is about to be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Allocation {
    /// Which slot.
    slot: u64,
    /// What the free list's head becomes once it is taken.
    next_free: u64,
}

/// Where a walk over a parent's slots stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cursor {
    /// Which run of the index the offset counts within.
    pub generation: u64,
    /// The slot the next pass starts at.
    pub offset: u64,
}

/// What an index says about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// How many times the index has been rewritten.
    pub generation: u64,
    /// One past the highest slot ever allocated.
    pub high_watermark: u64,
}

/// Where one child sits, and the generation that says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LookupResult {
    /// The generation the slot number counts within.
    pub generation: u64,
    /// The slot the child sits in.
    pub slot: u64,
}

/// What one pass of a migration got through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MigrationStats {
    /// How many sessions the pass looked at.
    pub candidate_reads: usize,
    /// How many of them turned out to be children nobody had indexed.
    pub indexed_edges: usize,
}

/// One parent's relationship index.
#[derive(Debug)]
pub struct RelationshipIndex<'store> {
    sessions: &'store SessionStore,
    parent_id: &'store SessionId,
}

impl<'store> RelationshipIndex<'store> {
    /// The index of the children of `parent_id`.
    #[must_use]
    pub const fn new(sessions: &'store SessionStore, parent_id: &'store SessionId) -> Self {
        Self { sessions, parent_id }
    }

    /// Makes sure `child_id` has a slot, giving it one if it has none.
    ///
    /// # Errors
    ///
    /// [`IndexError::InvalidIndex`] when the pointer file and the slot it names
    /// disagree, [`IndexError::SlotExhausted`] when there is no slot left to
    /// give, and otherwise whatever the store refuses with.
    pub async fn ensure_child(
        &self,
        child_id: &SubagentId,
        host: &SessionHost<'_>,
    ) -> Result<EnsureResult, IndexError> {
        let mut opened = self.open_writable().await?;
        let _lock = opened.acquire_lock(host).await?;
        let mut header = opened.load_header().await?;
        opened.recover_pending(&mut header).await?;

        if let Some(lookup) = opened.load_lookup_optional(child_id, header.storage_epoch).await? {
            let slot = opened.load_slot(lookup.slot, header.storage_epoch).await?;
            if !matches!(&slot, Slot::Occupied { child } if child == child_id) {
                return Err(IndexError::InvalidIndex);
            }
            return Ok(EnsureResult {
                slot: lookup.slot,
                generation: header.generation,
                changed: false,
            });
        }

        let allocation = if header.free_head == NO_SLOT {
            Allocation {
                slot: header.high_watermark,
                next_free: NO_SLOT,
            }
        } else {
            let free_slot = opened.load_slot(header.free_head, header.storage_epoch).await?;
            let Slot::Free { next_free } = free_slot else {
                return Err(IndexError::InvalidIndex);
            };
            Allocation {
                slot: header.free_head,
                next_free,
            }
        };
        if allocation.slot == NO_SLOT {
            return Err(IndexError::SlotExhausted);
        }

        header.pending = Some(Pending {
            kind: PendingKind::Allocate,
            slot: allocation.slot,
            next_free: allocation.next_free,
            child: child_id.clone(),
        });
        opened.save_header(&header).await?;
        opened.recover_pending(&mut header).await?;
        Ok(EnsureResult {
            slot: allocation.slot,
            generation: header.generation,
            changed: true,
        })
    }

    /// Gives back the slot `child_id` sits in, if it sits in one.
    ///
    /// `false` means the parent never had that child, which is not a refusal:
    /// a caller unindexing a child it has already unindexed is done.
    ///
    /// # Errors
    ///
    /// [`IndexError::InvalidIndex`] when the pointer file and the slot it names
    /// disagree, and otherwise whatever the store refuses with.
    pub async fn remove_child(&self, child_id: &SubagentId, host: &SessionHost<'_>) -> Result<bool, IndexError> {
        let mut opened = self.open_writable().await?;
        let _lock = opened.acquire_lock(host).await?;
        let mut header = opened.load_header().await?;
        opened.recover_pending(&mut header).await?;
        let Some(lookup) = opened.load_lookup_optional(child_id, header.storage_epoch).await? else {
            return Ok(false);
        };
        let slot = opened.load_slot(lookup.slot, header.storage_epoch).await?;
        if !matches!(&slot, Slot::Occupied { child } if child == child_id) {
            return Err(IndexError::InvalidIndex);
        }

        header.pending = Some(Pending {
            kind: PendingKind::Free,
            slot: lookup.slot,
            next_free: header.free_head,
            child: child_id.clone(),
        });
        opened.save_header(&header).await?;
        opened.recover_pending(&mut header).await?;
        Ok(true)
    }

    /// Retires every cursor anybody holds into this index.
    ///
    /// # Errors
    ///
    /// [`IndexError::GenerationExhausted`] when there is no next generation,
    /// and otherwise whatever the store refuses with.
    pub async fn bump_generation(&self, host: &SessionHost<'_>) -> Result<u64, IndexError> {
        let mut opened = self.open_writable().await?;
        let _lock = opened.acquire_lock(host).await?;
        let mut header = opened.load_header().await?;
        opened.recover_pending(&mut header).await?;
        header.generation = header
            .generation
            .checked_add(1)
            .ok_or(IndexError::GenerationExhausted)?;
        opened.save_header(&header).await?;
        Ok(header.generation)
    }

    /// Finishes whatever edit the last writer had started, if one was.
    ///
    /// Readers call this before reading, because a header naming an edit in
    /// flight is one no reader may answer from. It takes the lock only when
    /// there is something to finish.
    ///
    /// # Errors
    ///
    /// [`IndexError::RecoveryRequired`] when the store may not write and there
    /// is an edit to finish, and otherwise whatever the store refuses with.
    pub async fn recover_for_query(&self, host: &SessionHost<'_>) -> Result<(), IndexError> {
        let observed = {
            let mut opened = self.open_read_only().await?;
            opened.load_header().await?
        };
        if observed.pending.is_none() {
            return Ok(());
        }
        self.recover_under_lock(host).await
    }

    /// Puts the index back into a shape somebody may read.
    ///
    /// An edit that will not replay is one nothing can finish, so what the
    /// index says about its own slots is thrown away and a fresh storage epoch
    /// begun: the pages stay where they are and stop being read, which retires
    /// every cursor rather than answering one from slots that mean something
    /// else now.
    ///
    /// Nothing happens when the header has changed since the read that asked
    /// for this: somebody else has already been here.
    ///
    /// # Errors
    ///
    /// [`IndexError::RecoveryRequired`] when the store may not write, and
    /// otherwise whatever the store refuses with.
    pub async fn repair_for_query(&self, host: &SessionHost<'_>) -> Result<(), IndexError> {
        let observed = {
            let mut opened = self.open_read_only().await?;
            opened.load_header().await?
        };

        let mut opened = match self.open_writable().await {
            Ok(opened) => opened,
            Err(IndexError::StoreUnavailable) => return Err(IndexError::RecoveryRequired),
            Err(error) => return Err(error),
        };
        let _lock = opened.acquire_lock(host).await?;
        let mut current = opened.load_header().await?;
        if current != observed {
            return Ok(());
        }
        if current.pending.is_some() {
            let replayed = opened.recover_pending(&mut current).await;
            return match replayed {
                Err(IndexError::InvalidIndex) => opened.reset_derived(&current, host).await,
                other => other,
            };
        }
        opened.reset_derived(&current, host).await
    }

    /// Finishes the edit the last writer had started, under the lock.
    async fn recover_under_lock(&self, host: &SessionHost<'_>) -> Result<(), IndexError> {
        let mut opened = match self.open_writable().await {
            Ok(opened) => opened,
            Err(IndexError::StoreUnavailable) => return Err(IndexError::RecoveryRequired),
            Err(error) => return Err(error),
        };
        let _lock = opened.acquire_lock(host).await?;
        let mut header = opened.load_header().await?;
        let replayed = opened.recover_pending(&mut header).await;
        match replayed {
            Err(IndexError::InvalidIndex) => opened.reset_derived(&header, host).await,
            other => other,
        }
    }

    /// One pass over the parent's slots, from `cursor` or from the start.
    ///
    /// # Errors
    ///
    /// [`IndexError::StaleCursor`] when the cursor is from another run of the
    /// index or the header changed while the slots were being read,
    /// [`IndexError::InvalidCursor`] when it points past the slots,
    /// [`IndexError::CommitIndeterminate`] when an edit is still in flight, and
    /// otherwise whatever the store refuses with.
    pub async fn page(
        &self,
        cursor: Option<Cursor>,
        limit: PageLimit,
        scan: ScanLimit,
    ) -> Result<CandidatePage, IndexError> {
        let mut opened = self.open_read_only().await?;
        let header = opened.load_stable_header().await?;
        if let Some(cursor) = cursor {
            if cursor.generation != header.generation {
                return Err(IndexError::StaleCursor);
            }
            if cursor.offset > header.high_watermark {
                return Err(IndexError::InvalidCursor);
            }
        }
        let result = opened
            .scan_page(
                &header,
                cursor.map_or(0, |cursor| cursor.offset),
                limit.get(),
                scan.get(),
            )
            .await?;
        opened.verify_stable_header(&header).await?;
        Ok(result)
    }

    /// What the index says about itself.
    ///
    /// # Errors
    ///
    /// See [`RelationshipIndex::page`].
    pub async fn state(&self) -> Result<State, IndexError> {
        let mut opened = self.open_read_only().await?;
        let header = opened.load_stable_header().await?;
        opened.verify_stable_header(&header).await?;
        Ok(State {
            generation: header.generation,
            high_watermark: header.high_watermark,
        })
    }

    /// The child in one slot, or nothing when the slot is free.
    ///
    /// # Errors
    ///
    /// See [`RelationshipIndex::page`].
    pub async fn candidate_at(
        &self,
        expected_generation: u64,
        slot_index: u64,
    ) -> Result<Option<Candidate>, IndexError> {
        let mut opened = self.open_read_only().await?;
        let header = opened.load_stable_header().await?;
        if header.generation != expected_generation {
            return Err(IndexError::StaleCursor);
        }
        if slot_index >= header.high_watermark {
            return Err(IndexError::InvalidCursor);
        }
        let slot = opened.load_slot(slot_index, header.storage_epoch).await?;
        let Slot::Occupied { child } = slot else {
            return Ok(None);
        };
        opened.verify_stable_header(&header).await?;
        Ok(Some(Candidate {
            child_id: child,
            slot: slot_index,
        }))
    }

    /// Where one child sits, without walking the slots.
    ///
    /// # Errors
    ///
    /// [`IndexError::InvalidIndex`] when the pointer file names a slot that
    /// does not hold that child, and otherwise see [`RelationshipIndex::page`].
    pub async fn lookup_slot(&self, child_id: &SubagentId) -> Result<Option<LookupResult>, IndexError> {
        let mut opened = self.open_read_only().await?;
        let header = opened.load_stable_header().await?;
        let Some(lookup) = opened.load_lookup_optional(child_id, header.storage_epoch).await? else {
            opened.verify_stable_header(&header).await?;
            return Ok(None);
        };
        if lookup.slot >= header.high_watermark {
            return Err(IndexError::InvalidIndex);
        }
        let slot = opened.load_slot(lookup.slot, header.storage_epoch).await?;
        if !matches!(&slot, Slot::Occupied { child } if child == child_id) {
            return Err(IndexError::InvalidIndex);
        }
        opened.verify_stable_header(&header).await?;
        Ok(Some(LookupResult {
            generation: header.generation,
            slot: lookup.slot,
        }))
    }

    /// Indexes one page of the children an older runtime never indexed.
    ///
    /// A runtime that kept no relationship index still wrote each child's own
    /// record, and each record names its parent. One pass reads a page of
    /// sessions, asks each one whose child it is, and indexes the ones that say
    /// this parent. Where the pass got to is written into the header, so the
    /// next pass carries on rather than starting over.
    ///
    /// A session that will not open or whose record will not read is skipped
    /// rather than refused: a migration that stops at the first unreadable
    /// session never gets past it.
    ///
    /// # Errors
    ///
    /// Whatever indexing one child refuses with, and
    /// [`IndexError::StoreUnavailable`] when the page of sessions to look at
    /// could not be taken.
    pub async fn migrate_legacy_page(&self, host: &SessionHost<'_>) -> Result<MigrationStats, IndexError> {
        let continuation = self.migration_cursor().await?;
        let migration_page = relationship_migration_candidates(self.sessions, continuation, host)
            .await
            .map_err(|_| IndexError::StoreUnavailable)?;
        let mut stats = MigrationStats::default();
        for child_id in &migration_page.ids {
            stats.candidate_reads += 1;
            if child_id == self.parent_id {
                continue;
            }
            let Ok(mut capability) = self.sessions.open_subagent_control_read_only(child_id).await else {
                continue;
            };
            let loaded = control_store::Store::new(&mut capability, child_id.clone())
                .load_optional()
                .await;
            let Ok(Some(record)) = loaded else {
                continue;
            };
            let Some(parent_id) = record.parent_id else {
                continue;
            };
            if &parent_id != self.parent_id {
                continue;
            }
            let child = as_child(child_id);
            if self.ensure_child(&child, host).await?.changed {
                stats.indexed_edges += 1;
            }
        }
        // A pass that met no session but the parent's own, and reached the end
        // of the snapshot, has nothing worth remembering: starting over costs
        // the same one-session read, and remembering it would make a session
        // that has no children yet create its `subagent/` directory and index
        // before its first provider request.
        let met_another_session = migration_page.ids.iter().any(|id| id != self.parent_id);
        if met_another_session || migration_page.has_more {
            self.advance_migration(continuation, migration_page.cursor, host)
                .await?;
        }
        Ok(stats)
    }

    /// One pass over the parent's slots, starting where delivery left off.
    ///
    /// Delivery walks the slots in a ring so that no child starves behind a
    /// noisier sibling: the pass starts where the last one stopped and, when it
    /// runs out of slots with budget left over, carries on from the start.
    ///
    /// # Errors
    ///
    /// See [`RelationshipIndex::page`].
    pub async fn delivery_page(&self, limit: PageLimit, scan: ScanLimit) -> Result<CandidatePage, IndexError> {
        let mut opened = self.open_read_only().await?;
        let header = opened.load_stable_header().await?;
        if header.high_watermark == 0 {
            let result = opened.scan_page(&header, 0, limit.get(), scan.get()).await?;
            opened.verify_stable_header(&header).await?;
            return Ok(result);
        }
        let start = header.delivery_offset.min(header.high_watermark);
        let mut result = opened.scan_page(&header, start, limit.get(), scan.get()).await?;
        if !result.has_more && result.candidates.len() < limit.get() && result.slots_read < scan.get() && start != 0 {
            let remaining_limit = limit.get() - result.candidates.len();
            let remaining_scan = scan.get() - result.slots_read;
            let mut wrapped = opened.scan_page(&header, 0, remaining_limit, remaining_scan).await?;
            result.candidates.append(&mut wrapped.candidates);
            result.slots_read += wrapped.slots_read;
            result.next_offset = wrapped.next_offset;
            result.has_more = wrapped.has_more || wrapped.next_offset < start;
        }
        opened.verify_stable_header(&header).await?;
        Ok(result)
    }

    /// Writes down where delivery got to, if it is still where it was.
    ///
    /// Nothing happens when delivery has since moved: two deliveries running at
    /// once would otherwise each rewind the other.
    ///
    /// # Errors
    ///
    /// Whatever the store refuses with.
    pub async fn advance_delivery(
        &self,
        expected_start: u64,
        next_offset: u64,
        host: &SessionHost<'_>,
    ) -> Result<(), IndexError> {
        if self.delivery_already_at(next_offset).await? {
            return Ok(());
        }
        let mut opened = self.open_writable().await?;
        let _lock = opened.acquire_lock(host).await?;
        let mut header = opened.load_header().await?;
        opened.recover_pending(&mut header).await?;
        let current = if header.high_watermark == 0 {
            0
        } else {
            header.delivery_offset.min(header.high_watermark)
        };
        if current != expected_start {
            return Ok(());
        }
        header.delivery_offset = if header.high_watermark == 0 || next_offset >= header.high_watermark {
            0
        } else {
            next_offset
        };
        opened.save_header(&header).await
    }

    /// Whether recording `next_offset` would write down what is already written.
    ///
    /// A parent with no children has no index, and a delivery pass over it ends where it began.
    /// Writing that down would make the directory and the index for a session that has nothing to
    /// index, so it is asked of the read-only view first, which makes nothing.
    async fn delivery_already_at(&self, next_offset: u64) -> Result<bool, IndexError> {
        let mut opened = self.open_read_only().await?;
        let header = opened.load_stable_header().await?;
        opened.verify_stable_header(&header).await?;
        let target = if header.high_watermark == 0 || next_offset >= header.high_watermark {
            0
        } else {
            next_offset
        };
        Ok(target == header.delivery_offset)
    }

    /// How far the migration that fills this index has read.
    async fn migration_cursor(&self) -> Result<MigrationCursor, IndexError> {
        let mut opened = self.open_read_only().await?;
        let header = opened.load_stable_header().await?;
        opened.verify_stable_header(&header).await?;
        Ok(MigrationCursor {
            inode: header.migration.inode,
            size: header.migration.size,
            modified_ns: header.migration.mtime_ns,
            offset: header.migration.offset,
        })
    }

    /// Writes down where the migration got to, if it is still where it was.
    async fn advance_migration(
        &self,
        expected: MigrationCursor,
        next: MigrationCursor,
        host: &SessionHost<'_>,
    ) -> Result<(), IndexError> {
        let mut opened = self.open_writable().await?;
        let _lock = opened.acquire_lock(host).await?;
        let mut header = opened.load_header().await?;
        opened.recover_pending(&mut header).await?;
        if header.migration.inode != expected.inode
            || header.migration.size != expected.size
            || header.migration.mtime_ns != expected.modified_ns
            || header.migration.offset != expected.offset
        {
            return Ok(());
        }
        header.migration.inode = next.inode;
        header.migration.size = next.size;
        header.migration.mtime_ns = next.modified_ns;
        header.migration.offset = next.offset;
        opened.save_header(&header).await
    }

    /// A hold on the index that may write.
    async fn open_writable(&self) -> Result<Opened, IndexError> {
        self.sessions
            .open_subagent_control_writable(self.parent_id)
            .await
            .map(|capability| Opened { capability })
            .map_err(map_open)
    }

    /// A hold on the index that may only read.
    async fn open_read_only(&self) -> Result<Opened, IndexError> {
        self.sessions
            .open_subagent_control_read_only(self.parent_id)
            .await
            .map(|capability| Opened { capability })
            .map_err(map_open)
    }
}

/// A hold on the branch one parent's index lives in.
#[derive(Debug)]
struct Opened {
    capability: SessionChildCapability,
}

impl Opened {
    /// Takes the lock a writer of the index holds.
    async fn acquire_lock(
        &mut self,
        host: &SessionHost<'_>,
    ) -> Result<trogonai_harness_host::private_state::PrivateFileLock, IndexError> {
        self.capability
            .acquire_timed_advisory_lock(
                ManagedChildKind::SubagentControl,
                &lock_name(),
                LOCK_DEADLINE,
                host.clock.as_ref(),
                host.timer,
                host.cancel,
            )
            .await
            .map_err(map_child)
    }

    /// The header, or a fresh one when the index has never been written.
    async fn load_header(&mut self) -> Result<Header, IndexError> {
        let file = match self
            .capability
            .open_file_read_only(ManagedChildKind::SubagentControl, &header_name())
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Ok(Header::default()),
            Err(ChildStoreError::PathUnsafe) => return Err(IndexError::PathUnsafe),
            Err(_) => return Err(IndexError::StoreUnavailable),
        };
        let bytes = file
            .read_to_end(MAX_HEADER_BYTES)
            .await
            .map_err(|_| IndexError::InvalidIndex)?;
        Header::decode(&bytes).map_err(|_| IndexError::InvalidIndex)
    }

    /// The header, refused while an edit is in flight.
    async fn load_stable_header(&mut self) -> Result<Header, IndexError> {
        let header = self.load_header().await?;
        if header.pending.is_some() {
            return Err(IndexError::CommitIndeterminate);
        }
        Ok(header)
    }

    /// Refuses when the header has changed since it was read.
    async fn verify_stable_header(&mut self, expected: &Header) -> Result<(), IndexError> {
        if self.load_stable_header().await? == *expected {
            Ok(())
        } else {
            Err(IndexError::StaleCursor)
        }
    }

    /// Files the header, replacing whatever was there.
    ///
    /// A write that may or may not have landed is settled by reading the header back: one that
    /// already says what this write was going to say did land.
    async fn save_header(&mut self, header: &Header) -> Result<(), IndexError> {
        let bytes = header.encode();
        match self
            .capability
            .atomic_replace(ManagedChildKind::SubagentControl, &header_name(), &bytes)
            .await
        {
            Ok(_) => Ok(()),
            Err(ChildStoreError::CommitIndeterminate) => match self.load_header().await {
                Ok(observed) if observed == *header => Ok(()),
                _ => Err(IndexError::CommitIndeterminate),
            },
            Err(error) => Err(map_child(error)),
        }
    }

    /// One page of slots, or a fresh one when the page has never been written.
    async fn load_page(&mut self, number: u64, storage_epoch: u64) -> Result<Page, IndexError> {
        let name = page_name(number)?;
        let file = match self
            .capability
            .open_file_read_only(ManagedChildKind::SubagentControl, &name)
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Ok(Page::new(number, storage_epoch)),
            Err(ChildStoreError::PathUnsafe) => return Err(IndexError::PathUnsafe),
            Err(_) => return Err(IndexError::StoreUnavailable),
        };
        let bytes = file
            .read_to_end(MAX_PAGE_BYTES)
            .await
            .map_err(|_| IndexError::InvalidIndex)?;
        Page::decode(&bytes, number, storage_epoch).map_err(|_| IndexError::InvalidIndex)
    }

    /// Files one page of slots.
    async fn save_page(&mut self, page: &Page) -> Result<(), IndexError> {
        let name = page_name(page.number)?;
        self.capability
            .atomic_replace(ManagedChildKind::SubagentControl, &name, &page.encode())
            .await
            .map(drop)
            .map_err(map_child)
    }

    /// What is in one slot.
    async fn load_slot(&mut self, slot_index: u64, storage_epoch: u64) -> Result<Slot, IndexError> {
        if slot_index == NO_SLOT {
            return Err(IndexError::InvalidIndex);
        }
        let page = self.load_page(slot_index / PAGE_SLOTS as u64, storage_epoch).await?;
        Ok(page.slots[(slot_index % PAGE_SLOTS as u64) as usize].clone())
    }

    /// Puts `slot` in one slot's place.
    ///
    /// A repaired epoch reuses page filenames. Its first slot rewrites the
    /// whole page before any slot the previous epoch left there is readable,
    /// which is what `fresh_page` is for.
    async fn save_slot(
        &mut self,
        slot_index: u64,
        slot: Slot,
        storage_epoch: u64,
        fresh_page: bool,
    ) -> Result<(), IndexError> {
        if slot_index == NO_SLOT {
            return Err(IndexError::InvalidIndex);
        }
        let number = slot_index / PAGE_SLOTS as u64;
        let within = (slot_index % PAGE_SLOTS as u64) as usize;
        let mut page = if fresh_page {
            Page::new(number, storage_epoch)
        } else {
            self.load_page(number, storage_epoch).await?
        };
        page.slots[within] = slot;
        self.save_page(&page).await
    }

    /// Where a child's pointer file says it sits, if it has one this epoch.
    async fn load_lookup_optional(
        &mut self,
        child_id: &SubagentId,
        storage_epoch: u64,
    ) -> Result<Option<Lookup>, IndexError> {
        let name = lookup_name(child_id)?;
        let file = match self
            .capability
            .open_file_read_only(ManagedChildKind::SubagentControl, &name)
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Ok(None),
            Err(ChildStoreError::PathUnsafe) => return Err(IndexError::PathUnsafe),
            Err(_) => return Err(IndexError::StoreUnavailable),
        };
        let bytes = file
            .read_to_end(MAX_LOOKUP_BYTES)
            .await
            .map_err(|_| IndexError::InvalidIndex)?;
        let lookup = decode_lookup(&bytes)?;
        if lookup.child_id != *child_id {
            return Err(IndexError::InvalidIndex);
        }
        if lookup.storage_epoch != storage_epoch {
            return Ok(None);
        }
        Ok(Some(lookup))
    }

    /// Files a child's pointer file.
    async fn save_lookup(
        &mut self,
        child_id: &SubagentId,
        slot: u64,
        prior_free_next: u64,
        storage_epoch: u64,
    ) -> Result<(), IndexError> {
        let name = lookup_name(child_id)?;
        let bytes = encode_lookup(child_id, slot, prior_free_next, storage_epoch);
        self.capability
            .atomic_replace(ManagedChildKind::SubagentControl, &name, &bytes)
            .await
            .map(drop)
            .map_err(map_child)
    }

    /// Unfiles a child's pointer file.
    async fn delete_lookup(&mut self, child_id: &SubagentId) -> Result<(), IndexError> {
        let name = lookup_name(child_id)?;
        match self.capability.delete(ManagedChildKind::SubagentControl, &name).await {
            Ok(()) | Err(ChildStoreError::NotFound) => Ok(()),
            Err(ChildStoreError::PathUnsafe) => Err(IndexError::PathUnsafe),
            Err(_) => Err(IndexError::StoreUnavailable),
        }
    }

    /// Finishes the edit the header names, and clears it.
    ///
    /// A header naming no edit still has one thing to settle: an index written
    /// by a runtime that did not count its occupied slots is counted once, here,
    /// before anything relies on the count.
    async fn recover_pending(&mut self, header: &mut Header) -> Result<(), IndexError> {
        let Some(pending) = header.pending.clone() else {
            if header.active_count.is_some() {
                return Ok(());
            }
            header.active_count = Some(self.count_occupied(header).await?);
            return self.save_header(header).await;
        };

        match pending.kind {
            PendingKind::Allocate => {
                let fresh_page = pending.slot == header.high_watermark && pending.slot % PAGE_SLOTS as u64 == 0;
                if !fresh_page {
                    self.load_slot(pending.slot, header.storage_epoch).await?;
                }
                self.save_slot(
                    pending.slot,
                    Slot::Occupied {
                        child: pending.child.clone(),
                    },
                    header.storage_epoch,
                    fresh_page,
                )
                .await?;
                self.save_lookup(&pending.child, pending.slot, pending.next_free, header.storage_epoch)
                    .await?;
                if pending.slot == header.high_watermark {
                    header.high_watermark = header.high_watermark.checked_add(1).ok_or(IndexError::SlotExhausted)?;
                } else if header.free_head == pending.slot {
                    header.free_head = pending.next_free;
                } else {
                    return Err(IndexError::InvalidIndex);
                }
                if let Some(active_count) = header.active_count {
                    header.active_count = Some(active_count.checked_add(1).ok_or(IndexError::InvalidIndex)?);
                }
            }
            PendingKind::Free => {
                let slot = self.load_slot(pending.slot, header.storage_epoch).await?;
                if matches!(&slot, Slot::Occupied { child } if *child != pending.child) {
                    return Err(IndexError::InvalidIndex);
                }
                self.save_slot(
                    pending.slot,
                    Slot::Free {
                        next_free: pending.next_free,
                    },
                    header.storage_epoch,
                    false,
                )
                .await?;
                self.delete_lookup(&pending.child).await?;
                header.free_head = pending.slot;
                if let Some(active_count) = header.active_count {
                    if active_count == 0 {
                        return Err(IndexError::InvalidIndex);
                    }
                    header.active_count = Some(active_count - 1);
                }
            }
        }

        header.generation = header
            .generation
            .checked_add(1)
            .ok_or(IndexError::GenerationExhausted)?;
        header.pending = None;
        if header.active_count.is_none() {
            header.active_count = Some(self.count_occupied(header).await?);
        }
        self.save_header(header).await
    }

    /// How many of the slots below the watermark hold a child.
    async fn count_occupied(&mut self, header: &Header) -> Result<u64, IndexError> {
        let mut count: u64 = 0;
        let mut number: u64 = 0;
        let mut offset: u64 = 0;
        while offset < header.high_watermark {
            let page = self.load_page(number, header.storage_epoch).await?;
            let remaining = header.high_watermark - offset;
            let slots_to_read = remaining.min(PAGE_SLOTS as u64);
            for slot in &page.slots[..slots_to_read as usize] {
                if matches!(slot, Slot::Occupied { .. }) {
                    count = count.checked_add(1).ok_or(IndexError::InvalidIndex)?;
                }
            }
            offset += slots_to_read;
            number += 1;
        }
        Ok(count)
    }

    /// Begins a fresh storage epoch, leaving the pages where they are.
    ///
    /// The epoch and the generation are drawn rather than counted, so that
    /// nothing that held a cursor into the old run can be handed a number the
    /// old run also used. Both are moved off any number the previous header
    /// already had, because a repair that lands on the same pair is a repair
    /// nobody downstream can see happened.
    async fn reset_derived(&mut self, previous: &Header, host: &SessionHost<'_>) -> Result<(), IndexError> {
        let mut drawn = [[0u8; 8]; 2];
        host.entropy.fill(drawn.as_flattened_mut());
        let [epoch_bytes, generation_bytes] = drawn;
        let mut storage_epoch = u64::from_le_bytes(epoch_bytes);
        let mut generation = u64::from_le_bytes(generation_bytes);
        if storage_epoch == 0 || storage_epoch == previous.storage_epoch {
            storage_epoch = if previous.storage_epoch == 1 { 2 } else { 1 };
        }
        if generation == previous.generation {
            generation = generation.wrapping_add(1);
        }
        self.save_header(&Header {
            storage_epoch,
            generation,
            ..Header::default()
        })
        .await
    }

    /// One pass over the slots from `start_offset`, within both budgets.
    async fn scan_page(
        &mut self,
        header: &Header,
        start_offset: u64,
        limit: usize,
        scan_limit: usize,
    ) -> Result<CandidatePage, IndexError> {
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut offset = start_offset;
        let mut slots_read: usize = 0;
        while offset < header.high_watermark && candidates.len() < limit && slots_read < scan_limit {
            let number = offset / PAGE_SLOTS as u64;
            let page = self.load_page(number, header.storage_epoch).await?;
            let page_end = header.high_watermark.min(
                number
                    .checked_add(1)
                    .and_then(|next| next.checked_mul(PAGE_SLOTS as u64))
                    .ok_or(IndexError::InvalidIndex)?,
            );
            while offset < page_end && candidates.len() < limit && slots_read < scan_limit {
                let within = (offset % PAGE_SLOTS as u64) as usize;
                let current = offset;
                offset += 1;
                slots_read += 1;
                if let Slot::Occupied { child } = &page.slots[within] {
                    candidates.push(Candidate {
                        child_id: child.clone(),
                        slot: current,
                    });
                }
            }
        }
        Ok(CandidatePage {
            generation: header.generation,
            start_offset,
            next_offset: offset,
            high_watermark: header.high_watermark,
            candidates,
            slots_read,
            has_more: offset < header.high_watermark,
        })
    }
}

/// The bytes a child's pointer file holds.
#[expect(
    clippy::expect_used,
    reason = "a subagent id is held to MAX_SESSION_ID_BYTES, 255, so its length always fits a u16"
)]
fn encode_lookup(child_id: &SubagentId, slot: u64, prior_free_next: u64, storage_epoch: u64) -> Vec<u8> {
    let child = child_id.as_str().as_bytes();
    let mut bytes = Vec::with_capacity(LOOKUP_MAGIC.len() + 30 + child.len());
    bytes.extend_from_slice(LOOKUP_MAGIC);
    bytes.extend_from_slice(&LOOKUP_SCHEMA_VERSION.to_le_bytes());
    bytes.extend_from_slice(&storage_epoch.to_le_bytes());
    bytes.extend_from_slice(&slot.to_le_bytes());
    bytes.extend_from_slice(&prior_free_next.to_le_bytes());
    let child_len = u16::try_from(child.len()).expect("a child identifier is at most 255 bytes long");
    bytes.extend_from_slice(&child_len.to_le_bytes());
    bytes.extend_from_slice(child);
    bytes
}

/// What a child's pointer file says, if it says anything the runtime wrote.
fn decode_lookup(bytes: &[u8]) -> Result<Lookup, IndexError> {
    let mut cursor = ByteCursor::new(bytes);
    if cursor.take(LOOKUP_MAGIC.len())? != LOOKUP_MAGIC {
        return Err(IndexError::InvalidIndex);
    }
    let version = cursor.read_u32()?;
    if version != LEGACY_LOOKUP_SCHEMA_VERSION && version != LOOKUP_SCHEMA_VERSION {
        return Err(IndexError::InvalidIndex);
    }
    let storage_epoch = if version == LOOKUP_SCHEMA_VERSION {
        cursor.read_u64()?
    } else {
        0
    };
    let slot = cursor.read_u64()?;
    let prior_free_next = cursor.read_u64()?;
    let child_len = cursor.read_u16()? as usize;
    let child = cursor.take(child_len)?;
    if !cursor.done() {
        return Err(IndexError::InvalidIndex);
    }
    let child_id = std::str::from_utf8(child)
        .ok()
        .and_then(|child| SubagentId::new(child).ok())
        .ok_or(IndexError::InvalidIndex)?;
    Ok(Lookup {
        storage_epoch,
        slot,
        prior_free_next,
        child_id,
    })
}

/// A walk through stored bytes that cannot walk off the end of them.
struct ByteCursor<'bytes> {
    bytes: &'bytes [u8],
    offset: usize,
}

impl<'bytes> ByteCursor<'bytes> {
    const fn new(bytes: &'bytes [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'bytes [u8], IndexError> {
        let end = self.offset.checked_add(len).ok_or(IndexError::InvalidIndex)?;
        let taken = self.bytes.get(self.offset..end).ok_or(IndexError::InvalidIndex)?;
        self.offset = end;
        Ok(taken)
    }

    fn take_array<const N: usize>(&mut self) -> Result<[u8; N], IndexError> {
        self.take(N)?.first_chunk().copied().ok_or(IndexError::InvalidIndex)
    }

    fn read_u16(&mut self) -> Result<u16, IndexError> {
        Ok(u16::from_le_bytes(self.take_array()?))
    }

    fn read_u32(&mut self) -> Result<u32, IndexError> {
        Ok(u32::from_le_bytes(self.take_array()?))
    }

    fn read_u64(&mut self) -> Result<u64, IndexError> {
        Ok(u64::from_le_bytes(self.take_array()?))
    }

    const fn done(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

/// What the index's header is filed under.
fn header_name() -> ManagedName {
    const { ManagedName::from_static(SUBAGENT_RELATIONSHIP_INDEX_FILE) }
}

/// What the lock a writer of the index holds is filed under.
fn lock_name() -> ManagedName {
    const { ManagedName::from_static(LOCK_FILE) }
}

/// What the page with this number is filed under.
fn page_name(number: u64) -> Result<ManagedName, IndexError> {
    ManagedName::new(page_file_name(number)).map_err(map_child)
}

/// What this child's pointer file is filed under.
///
/// The name is the digest of the identifier rather than the identifier, so that
/// a branch holding thousands of them holds names of one fixed length.
fn lookup_name(child_id: &SubagentId) -> Result<ManagedName, IndexError> {
    ManagedName::new(format!(
        "relationship-child-{}.bin",
        ContentHash::of(child_id.as_str().as_bytes())
    ))
    .map_err(map_child)
}

#[cfg(test)]
mod tests;
