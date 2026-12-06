//! One bounded page of the tree that hangs off a root.
//!
//! A snapshot is a depth-first walk over the relationship indexes, and it is
//! taken without holding a single lock. That is deliberate: a tree of any size
//! cannot be locked whole, and a reader that tried would stop every writer in
//! the tree for as long as it took to read. What a snapshot gives instead is a
//! page that is honest about being a page. Every frame of the walk carries the
//! index generation it was read at, and the cursor a caller gets back carries
//! those generations too, so the walk that resumes from it either resumes
//! against the same tree or refuses.
//!
//! Refusing is not the whole answer, because a tree somebody is actively
//! building would then never finish being read. A walk that finds the tree moved
//! answers with a snapshot marked as needing a restart: no nodes, no cursor, and
//! the revision it got as far as. The caller starts again rather than being told
//! it cannot look.
//!
//! Two budgets bound the walk regardless of what it finds. It reads no more
//! index slots than [`MAX_SNAPSHOT_RELATIONSHIP_READS`], and it takes no more
//! than [`MAX_SNAPSHOT_MIGRATION_PAGES`] passes at moving old-format children
//! into an index, so one page of one snapshot cannot turn into a walk of the
//! whole store.
//!
//! Anything a single child refuses is a diagnostic rather than a refusal: one
//! unreadable record in a tree of a hundred should cost the reader that one
//! node, not the page.

use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::SessionId;

use crate::configuration::Configuration;
use crate::control_store;
use crate::lifecycle::{Mode, State};
use crate::limits::MAX_PAGE_LIMIT;
use crate::paging::PageLimit;
use crate::relationship_index::{Cursor, IndexError, MAX_CANDIDATE_READS, ScanLimit};

use super::failure::{Failure, FailureCode};
use super::{MAX_ANCESTRY_DEPTH, Manager, as_child, as_session};

mod constants;

use constants::{MAX_SNAPSHOT_DIAGNOSTICS, MAX_TREE_CURSOR_BYTES, TREE_CURSOR_FRAME_BYTES, TREE_CURSOR_PREFIX};
pub use constants::{MAX_SNAPSHOT_MIGRATION_PAGES, MAX_SNAPSHOT_RELATIONSHIP_READS};

/// Something about a node that a reader should be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TreeRelationshipIssue {
    /// The node names a parent that the walk did not find.
    MissingParent,
}

impl TreeRelationshipIssue {
    /// The word a reader is shown this issue as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MissingParent => "missing_parent",
        }
    }
}

/// Why one child is missing from a page that otherwise finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TreeDiagnosticCode {
    /// The session would not open.
    SessionUnavailable,
    /// What is filed as its control record is not one.
    ControlRecordInvalid,
    /// Its control record holds more than the runtime will read.
    ControlRecordTooLarge,
    /// Something on the way to its record is not the runtime's to follow.
    ControlPathUnsafe,
    /// The walk reached the same session twice.
    RelationshipCycle,
    /// The walk ran deeper than the runtime goes.
    GraphTooDeep,
    /// The store would not answer.
    StoreFailure,
}

impl TreeDiagnosticCode {
    /// The word a reader is shown this code as.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SessionUnavailable => "session_unavailable",
            Self::ControlRecordInvalid => "control_record_invalid",
            Self::ControlRecordTooLarge => "control_record_too_large",
            Self::ControlPathUnsafe => "control_path_unsafe",
            Self::RelationshipCycle => "relationship_cycle",
            Self::GraphTooDeep => "graph_too_deep",
            Self::StoreFailure => "store_failure",
        }
    }
}

/// One child the page could not say anything about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeDiagnostic {
    /// Which child.
    pub session_id: SessionId,
    /// Why not.
    pub code: TreeDiagnosticCode,
}

/// Where a walk had got to, as text a caller may hand back.
///
/// Opaque on purpose: what is in it is the generation of every index frame the
/// walk was standing in, and a caller that took it apart would be reading a
/// promise this module does not make.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TreeCursor(String);

impl TreeCursor {
    /// Reads back cursor text a caller was given.
    #[must_use]
    pub fn from_text(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The text to hand a caller.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What part of a tree somebody asked to see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeQuery {
    /// The session at the top of the tree.
    pub root_id: SessionId,
    /// Where the last page left off, when this is not the first one.
    pub cursor: Option<TreeCursor>,
    /// A child to open the tree down to, when nobody has paged yet.
    pub anchor_id: Option<SessionId>,
    /// How many nodes the page holds.
    pub limit: PageLimit,
}

impl TreeQuery {
    /// The first page of that root's tree, at the usual size.
    #[must_use]
    pub fn new(root_id: SessionId) -> Self {
        Self {
            root_id,
            cursor: None,
            anchor_id: None,
            limit: PageLimit::default(),
        }
    }
}

/// One child, as a page of the tree describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeNode {
    /// Which child.
    pub child_id: SessionId,
    /// Whose child it is.
    pub parent_id: SessionId,
    /// What it is called.
    pub name: String,
    /// Whether it stops after one turn.
    pub mode: Mode,
    /// What it is doing.
    pub state: State,
    /// Which version of the child this describes.
    pub generation: u64,
    /// How far below the root it sits.
    pub depth: usize,
    /// Something about it a reader should be shown.
    pub relationship_issue: Option<TreeRelationshipIssue>,
}

/// One bounded page of a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeSnapshot {
    /// The session at the top of the tree.
    pub root_id: SessionId,
    /// The generation the root's index was at.
    pub revision: u64,
    /// Whether the tree moved and the caller should start again.
    pub restart_required: bool,
    /// The children this page holds, in walk order.
    pub nodes: Vec<TreeNode>,
    /// Where this page started.
    pub page_cursor: Option<TreeCursor>,
    /// Where the next page starts, when there is one.
    pub next_cursor: Option<TreeCursor>,
    /// The children this page could not say anything about.
    pub diagnostics: Vec<TreeDiagnostic>,
    /// Whether there were more diagnostics than the page keeps.
    pub diagnostics_truncated: bool,
}

/// A page of a tree, or why there is not one.
pub type SnapshotResult = Result<TreeSnapshot, Failure>;

/// How much work one snapshot turned out to be.
///
/// Counted unconditionally here and handed back beside the page, which is the same numbers
/// without the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SnapshotCounters {
    /// How many sessions the walk looked at.
    pub discovery_session_ids: usize,
    /// How many times it read an index.
    pub relationship_reads: usize,
    /// How many times it read a control record.
    pub control_reads: usize,
    /// How many indexed children it took ownership of.
    pub candidates_owned: usize,
}

/// How deep a walk goes before it calls the tree malformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DepthLimit(usize);

impl DepthLimit {
    /// As deep as a walk ever goes.
    pub const MAX: Self = Self(MAX_ANCESTRY_DEPTH);

    /// That depth, if a walk could be held to it.
    ///
    /// Checked once here instead, so the walk has nothing left to assert.
    #[must_use]
    pub const fn new(requested: usize) -> Option<Self> {
        if requested == 0 || requested > MAX_ANCESTRY_DEPTH {
            None
        } else {
            Some(Self(requested))
        }
    }

    /// The depth.
    const fn get(self) -> usize {
        self.0
    }
}

/// One frame of a walk, as the cursor text spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TreeCursorFrame {
    /// The generation that frame's index was read at.
    generation: u64,
    /// The slot the frame's next pass starts at.
    next_offset: u64,
}

/// One frame of a walk in progress.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TraversalFrame {
    /// Whose children this frame is walking.
    parent_id: SessionId,
    /// The generation its index was read at.
    generation: u64,
    /// The slot the next pass starts at.
    next_offset: u64,
    /// One past the highest slot that index ever allocated.
    high_watermark: u64,
}

/// A walk in progress.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TreeTraversal {
    /// The frames, root first.
    frames: Vec<TraversalFrame>,
    /// The generation the root's index was read at.
    root_generation: u64,
    /// Whether the walk was opened down to an anchor rather than from the root.
    anchored: bool,
}

/// What stopped a walk from being started or resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TraversalError {
    /// The cursor is not one this module wrote.
    InvalidCursor,
    /// The cursor is one this module wrote, about a tree that has since moved.
    StaleCursor,
    /// The store would not answer.
    StoreFailure,
}

impl From<IndexError> for TraversalError {
    fn from(error: IndexError) -> Self {
        match error {
            IndexError::InvalidCursor => Self::InvalidCursor,
            IndexError::StaleCursor | IndexError::CommitIndeterminate => Self::StaleCursor,
            IndexError::InvalidIndex
            | IndexError::LockBusy
            | IndexError::LockUnsupported
            | IndexError::Cancelled
            | IndexError::PathUnsafe
            | IndexError::SessionNotFound
            | IndexError::StoreUnavailable
            | IndexError::RecoveryRequired
            | IndexError::GenerationExhausted
            | IndexError::SlotExhausted => Self::StoreFailure,
        }
    }
}

impl Manager<'_> {
    /// One bounded page of the tree that hangs off the query's root.
    pub async fn snapshot(&self, host: &SessionHost<'_>, query: &TreeQuery) -> SnapshotResult {
        self.snapshot_with_counters(host, query).await.0
    }

    /// The same page, and how much work it was.
    pub async fn snapshot_with_counters(
        &self,
        host: &SessionHost<'_>,
        query: &TreeQuery,
    ) -> (SnapshotResult, SnapshotCounters) {
        self.snapshot_with_depth_limit(host, query, DepthLimit::MAX).await
    }

    /// The same page, refusing a tree deeper than that.
    pub async fn snapshot_with_depth_limit(
        &self,
        host: &SessionHost<'_>,
        query: &TreeQuery,
        depth_limit: DepthLimit,
    ) -> (SnapshotResult, SnapshotCounters) {
        let mut counters = SnapshotCounters::default();
        let result = self.walk_tree(host, query, depth_limit, &mut counters).await;
        (result, counters)
    }

    /// The walk itself.
    async fn walk_tree(
        &self,
        host: &SessionHost<'_>,
        query: &TreeQuery,
        depth_limit: DepthLimit,
        counters: &mut SnapshotCounters,
    ) -> SnapshotResult {
        let root = self.backend.relationships(&query.root_id);
        root.recover_for_query(host)
            .await
            .map_err(|_| Failure::snapshot(FailureCode::StoreFailure))?;
        let root_migration = root.migrate_legacy_page(host).await.unwrap_or_default();
        let mut migration_pages: usize = 1;
        counters.discovery_session_ids += root_migration.candidate_reads;
        counters.control_reads += root_migration.candidate_reads;
        counters.candidates_owned += root_migration.candidate_reads;

        let anchor_id = if query.cursor.is_none() {
            query.anchor_id.as_ref()
        } else {
            None
        };
        let mut traversal = match self
            .initialize_tree_traversal(host, &query.root_id, query.cursor.as_ref(), anchor_id, counters)
            .await
        {
            Ok(traversal) => traversal,
            Err(TraversalError::InvalidCursor) => {
                return Err(Failure::snapshot(FailureCode::InvalidSnapshotQuery));
            }
            Err(TraversalError::StaleCursor) => {
                return Ok(restart_snapshot(query.root_id.clone(), 0));
            }
            Err(TraversalError::StoreFailure) => {
                return Err(Failure::snapshot(FailureCode::StoreFailure));
            }
        };

        let page_cursor = if let Some(cursor) = query.cursor.as_ref() {
            Some(cursor.clone())
        } else if traversal.anchored {
            Some(encode_tree_cursor(&traversal.frames))
        } else {
            None
        };

        let mut nodes: Vec<TreeNode> = Vec::new();
        let mut diagnostics: Vec<TreeDiagnostic> = Vec::new();
        let mut diagnostics_truncated = false;
        let mut slots_read: usize = 0;
        while nodes.len() < query.limit.get() && slots_read < MAX_SNAPSHOT_RELATIONSHIP_READS {
            drop_finished_frames(&mut traversal.frames);
            let Some(frame_index) = traversal.frames.len().checked_sub(1) else {
                break;
            };

            let remaining_reads = ScanLimit::new(MAX_SNAPSHOT_RELATIONSHIP_READS - slots_read)
                .expect("the loop only runs while some of the budget is left");
            let frame = &traversal.frames[frame_index];
            let parent_index = self.backend.relationships(&frame.parent_id);
            let candidate_page = match parent_index
                .page(
                    Some(Cursor {
                        generation: frame.generation,
                        offset: frame.next_offset,
                    }),
                    PageLimit::new(1).expect("one node is a page of nodes"),
                    remaining_reads,
                )
                .await
            {
                Ok(page) => page,
                Err(IndexError::StaleCursor | IndexError::CommitIndeterminate) => {
                    return Ok(restart_snapshot(query.root_id.clone(), traversal.root_generation));
                }
                Err(IndexError::InvalidIndex) => {
                    let _ = parent_index.repair_for_query(host).await;
                    return Ok(restart_snapshot(query.root_id.clone(), traversal.root_generation));
                }
                Err(_) => return Err(Failure::snapshot(FailureCode::StoreFailure)),
            };
            drop(parent_index);
            slots_read += candidate_page.slots_read;
            counters.discovery_session_ids += candidate_page.slots_read;
            counters.relationship_reads += 1;
            counters.candidates_owned += candidate_page.candidates.len();
            let frame = &mut traversal.frames[frame_index];
            frame.next_offset = candidate_page.next_offset;
            frame.high_watermark = candidate_page.high_watermark;
            let Some(candidate) = candidate_page.candidates.first() else {
                continue;
            };
            let child_id = as_session(&candidate.child_id);

            if tree_path_contains(&traversal.frames, &child_id) {
                return Err(Failure::snapshot(FailureCode::RelationshipCycle));
            }
            let depth = frame_index;
            if depth == depth_limit.get() - 1 {
                return Err(Failure::snapshot(FailureCode::GraphTooDeep));
            }
            counters.control_reads += 1;
            let record = self
                .load_indexed_tree_record(&child_id, &mut diagnostics, &mut diagnostics_truncated)
                .await;
            let Some(record) = record else { continue };
            let Some(canonical_parent) = record.parent_id.as_ref() else {
                continue;
            };
            if *canonical_parent != traversal.frames[frame_index].parent_id {
                continue;
            }
            nodes.push(tree_node_from_record(&record, canonical_parent.clone(), depth));

            if migration_pages < MAX_SNAPSHOT_MIGRATION_PAGES {
                let child_index = self.backend.relationships(&child_id);
                if child_index.recover_for_query(host).await.is_err() {
                    return Err(Failure::snapshot(FailureCode::StoreFailure));
                }
                let migration = child_index.migrate_legacy_page(host).await.unwrap_or_default();
                migration_pages += 1;
                counters.discovery_session_ids += migration.candidate_reads;
                counters.control_reads += migration.candidate_reads;
                counters.candidates_owned += migration.candidate_reads;
            }

            let child_state = match self.relationship_state_for_query(host, &child_id).await {
                Ok(state) => state,
                Err(TraversalError::StaleCursor) => {
                    return Ok(restart_snapshot(query.root_id.clone(), traversal.root_generation));
                }
                Err(_) => return Err(Failure::snapshot(FailureCode::StoreFailure)),
            };
            counters.relationship_reads += 1;
            if child_state.high_watermark != 0 {
                traversal.frames.push(TraversalFrame {
                    parent_id: child_id,
                    generation: child_state.generation,
                    next_offset: 0,
                    high_watermark: child_state.high_watermark,
                });
            }
        }

        drop_finished_frames(&mut traversal.frames);
        let next_cursor = if traversal.frames.is_empty() {
            None
        } else {
            Some(encode_tree_cursor(&traversal.frames))
        };
        Ok(TreeSnapshot {
            root_id: query.root_id.clone(),
            revision: traversal.root_generation,
            restart_required: false,
            nodes,
            page_cursor,
            next_cursor,
            diagnostics,
            diagnostics_truncated,
        })
    }

    /// Where the walk starts: from a cursor, from an anchor, or from the root.
    async fn initialize_tree_traversal(
        &self,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        raw_cursor: Option<&TreeCursor>,
        anchor_id: Option<&SessionId>,
        counters: &mut SnapshotCounters,
    ) -> Result<TreeTraversal, TraversalError> {
        if let Some(raw) = raw_cursor {
            let frames = parse_tree_cursor(raw)?;
            return self.reconstruct_tree_traversal(host, root_id, &frames, counters).await;
        }
        if let Some(anchor) = anchor_id
            && anchor != root_id
            && let Some(traversal) = self.anchor_tree_traversal(host, root_id, anchor, counters).await?
        {
            return Ok(traversal);
        }
        let root_state = self.relationship_state_for_query(host, root_id).await?;
        counters.relationship_reads += 1;
        Ok(TreeTraversal {
            frames: vec![TraversalFrame {
                parent_id: root_id.clone(),
                generation: root_state.generation,
                next_offset: 0,
                high_watermark: root_state.high_watermark,
            }],
            root_generation: root_state.generation,
            anchored: false,
        })
    }

    /// Rebuilds the walk a cursor describes, refusing one the tree outgrew.
    ///
    /// Every frame is checked against the tree as it is now: the generation has
    /// to match, the offset has to still be within the index, the child the
    /// previous frame was standing on has to still be there, and it has to still
    /// name that frame as its parent. A cursor that passes all of that describes
    /// a walk that can be continued rather than one that merely parses.
    async fn reconstruct_tree_traversal(
        &self,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        cursor_frames: &[TreeCursorFrame],
        counters: &mut SnapshotCounters,
    ) -> Result<TreeTraversal, TraversalError> {
        if cursor_frames.is_empty() || cursor_frames.len() > MAX_ANCESTRY_DEPTH + 1 {
            return Err(TraversalError::InvalidCursor);
        }
        let root_state = self.relationship_state_for_query(host, root_id).await?;
        counters.relationship_reads += 1;
        if root_state.generation != cursor_frames[0].generation
            || cursor_frames[0].next_offset > root_state.high_watermark
        {
            return Err(TraversalError::StaleCursor);
        }
        let mut traversal = TreeTraversal {
            frames: vec![TraversalFrame {
                parent_id: root_id.clone(),
                generation: root_state.generation,
                next_offset: cursor_frames[0].next_offset,
                high_watermark: root_state.high_watermark,
            }],
            root_generation: root_state.generation,
            anchored: false,
        };
        for (index, cursor_frame) in cursor_frames.iter().enumerate().skip(1) {
            let previous = traversal.frames[index - 1].clone();
            if previous.next_offset == 0 {
                return Err(TraversalError::InvalidCursor);
            }
            let candidate = self
                .backend
                .relationships(&previous.parent_id)
                .candidate_at(previous.generation, previous.next_offset - 1)
                .await?
                .ok_or(TraversalError::StaleCursor)?;
            counters.relationship_reads += 1;
            counters.candidates_owned += 1;
            counters.control_reads += 1;
            let child_id = as_session(&candidate.child_id);
            if tree_path_contains(&traversal.frames, &child_id) {
                return Err(TraversalError::StaleCursor);
            }
            let parent = self.read_tree_parent(&child_id).await?;
            if parent.as_ref() != Some(&previous.parent_id) {
                return Err(TraversalError::StaleCursor);
            }
            let state = self.relationship_state_for_query(host, &child_id).await?;
            counters.relationship_reads += 1;
            if state.generation != cursor_frame.generation || cursor_frame.next_offset > state.high_watermark {
                return Err(TraversalError::StaleCursor);
            }
            traversal.frames.push(TraversalFrame {
                parent_id: child_id,
                generation: state.generation,
                next_offset: cursor_frame.next_offset,
                high_watermark: state.high_watermark,
            });
        }
        Ok(traversal)
    }

    /// Opens the tree down to one child, so the first page shows it.
    ///
    /// [`None`] when the anchor does not hang off this root at all, which is not
    /// a refusal: the caller asked to be shown a child, and the answer is that
    /// this tree does not hold it, so the walk starts from the root instead.
    async fn anchor_tree_traversal(
        &self,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        anchor_id: &SessionId,
        counters: &mut SnapshotCounters,
    ) -> Result<Option<TreeTraversal>, TraversalError> {
        let mut reverse_path: Vec<SessionId> = Vec::new();
        let mut current = anchor_id.clone();
        let mut reaches_root = false;
        loop {
            if reverse_path.contains(&current) || reverse_path.len() == MAX_ANCESTRY_DEPTH {
                return Ok(None);
            }
            reverse_path.push(current.clone());
            let parent = self.read_tree_parent(&current).await?;
            counters.control_reads += 1;
            let Some(parent) = parent else { break };
            if parent == *root_id {
                reaches_root = true;
                break;
            }
            current = parent;
        }
        if !reaches_root {
            return Ok(None);
        }

        let root_state = self.relationship_state_for_query(host, root_id).await?;
        counters.relationship_reads += 1;
        let mut traversal = TreeTraversal {
            frames: vec![TraversalFrame {
                parent_id: root_id.clone(),
                generation: root_state.generation,
                next_offset: 0,
                high_watermark: root_state.high_watermark,
            }],
            root_generation: root_state.generation,
            anchored: true,
        };

        for reverse_index in (0..reverse_path.len()).rev() {
            let child_id = reverse_path[reverse_index].clone();
            let frame_index = traversal.frames.len() - 1;
            let parent_frame = traversal.frames[frame_index].clone();
            let Some(lookup) = self
                .backend
                .relationships(&parent_frame.parent_id)
                .lookup_slot(&as_child(&child_id))
                .await?
            else {
                return Ok(None);
            };
            counters.relationship_reads += 1;
            if lookup.generation != parent_frame.generation {
                return Err(TraversalError::StaleCursor);
            }
            if reverse_index == 0 {
                traversal.frames[frame_index].next_offset = lookup.slot;
                return Ok(Some(traversal));
            }
            traversal.frames[frame_index].next_offset = lookup.slot + 1;
            let child_state = self.relationship_state_for_query(host, &child_id).await?;
            counters.relationship_reads += 1;
            traversal.frames.push(TraversalFrame {
                parent_id: child_id,
                generation: child_state.generation,
                next_offset: 0,
                high_watermark: child_state.high_watermark,
            });
        }
        Ok(None)
    }

    /// What that session's index says about itself, after any repair it needs.
    async fn relationship_state_for_query(
        &self,
        host: &SessionHost<'_>,
        parent_id: &SessionId,
    ) -> Result<crate::relationship_index::State, TraversalError> {
        let index = self.backend.relationships(parent_id);
        index.recover_for_query(host).await?;
        Ok(index.state().await?)
    }

    /// Who that child's record says its parent is.
    ///
    /// A session that is not there reads as a child with no parent rather than
    /// as a refusal, because the walk that calls this is checking whether an
    /// edge still holds and a session that is gone is an edge that does not.
    async fn read_tree_parent(&self, child_id: &SessionId) -> Result<Option<SessionId>, TraversalError> {
        let mut capability = match self.backend.read(child_id).await {
            Ok(capability) => capability,
            Err(error) => {
                return match FailureCode::from(error) {
                    FailureCode::SessionNotFound => Ok(None),
                    _ => Err(TraversalError::StoreFailure),
                };
            }
        };
        let record = capability
            .control()
            .load_optional()
            .await
            .map_err(|_| TraversalError::StoreFailure)?;
        Ok(record.and_then(|record| record.parent_id))
    }

    /// That child's control record, or a diagnostic saying why not.
    async fn load_indexed_tree_record(
        &self,
        child_id: &SessionId,
        diagnostics: &mut Vec<TreeDiagnostic>,
        truncated: &mut bool,
    ) -> Option<control_store::Record> {
        let mut capability = match self.backend.read(child_id).await {
            Ok(capability) => capability,
            Err(error) => {
                let code = match FailureCode::from(error) {
                    FailureCode::SessionNotFound => TreeDiagnosticCode::SessionUnavailable,
                    FailureCode::ControlPathUnsafe => TreeDiagnosticCode::ControlPathUnsafe,
                    _ => TreeDiagnosticCode::StoreFailure,
                };
                append_tree_diagnostic(diagnostics, truncated, child_id, code);
                return None;
            }
        };
        match capability.control().load_optional().await {
            Ok(record) => record,
            Err(error) => {
                let code = match error {
                    control_store::LoadError::Invalid | control_store::LoadError::UnsupportedSchema(_) => {
                        TreeDiagnosticCode::ControlRecordInvalid
                    }
                    control_store::LoadError::TooLarge => TreeDiagnosticCode::ControlRecordTooLarge,
                    control_store::LoadError::NotFound | control_store::LoadError::Child(_) => {
                        match FailureCode::from(error) {
                            FailureCode::ControlPathUnsafe => TreeDiagnosticCode::ControlPathUnsafe,
                            _ => TreeDiagnosticCode::StoreFailure,
                        }
                    }
                };
                append_tree_diagnostic(diagnostics, truncated, child_id, code);
                None
            }
        }
    }
}

/// A page that says the tree moved and the caller should start again.
fn restart_snapshot(root_id: SessionId, revision: u64) -> TreeSnapshot {
    TreeSnapshot {
        root_id,
        revision,
        restart_required: true,
        nodes: Vec::new(),
        page_cursor: None,
        next_cursor: None,
        diagnostics: Vec::new(),
        diagnostics_truncated: false,
    }
}

/// Drops every frame at the end of the walk that has nothing left in it.
fn drop_finished_frames(frames: &mut Vec<TraversalFrame>) {
    while let Some(frame) = frames.last() {
        if frame.next_offset < frame.high_watermark {
            break;
        }
        frames.pop();
    }
}

/// The frames that cursor text names.
///
/// # Errors
///
/// [`TraversalError::InvalidCursor`] for anything this module did not write.
fn parse_tree_cursor(raw: &TreeCursor) -> Result<Vec<TreeCursorFrame>, TraversalError> {
    let text = raw.as_str();
    if text.len() > MAX_TREE_CURSOR_BYTES {
        return Err(TraversalError::InvalidCursor);
    }
    let body = text
        .strip_prefix(TREE_CURSOR_PREFIX)
        .ok_or(TraversalError::InvalidCursor)?;
    let mut frames: Vec<TreeCursorFrame> = Vec::new();
    for part in body.split(',') {
        if part.len() != TREE_CURSOR_FRAME_BYTES || part.as_bytes()[16] != b':' {
            return Err(TraversalError::InvalidCursor);
        }
        if frames.len() == MAX_ANCESTRY_DEPTH + 1 {
            return Err(TraversalError::InvalidCursor);
        }
        frames.push(TreeCursorFrame {
            generation: u64::from_str_radix(&part[..16], 16).map_err(|_| TraversalError::InvalidCursor)?,
            next_offset: u64::from_str_radix(&part[17..], 16).map_err(|_| TraversalError::InvalidCursor)?,
        });
    }
    if frames.is_empty() {
        return Err(TraversalError::InvalidCursor);
    }
    Ok(frames)
}

/// The cursor text for a walk that got this far.
fn encode_tree_cursor(frames: &[TraversalFrame]) -> TreeCursor {
    let mut text = String::from(TREE_CURSOR_PREFIX);
    for (index, frame) in frames.iter().enumerate() {
        if index != 0 {
            text.push(',');
        }
        text.push_str(&format!("{:016x}:{:016x}", frame.generation, frame.next_offset));
    }
    TreeCursor(text)
}

/// Whether the walk is already standing inside that session.
fn tree_path_contains(frames: &[TraversalFrame], child_id: &SessionId) -> bool {
    frames.iter().any(|frame| frame.parent_id == *child_id)
}

/// Adds a diagnostic, or notes that there were more than the page keeps.
fn append_tree_diagnostic(
    diagnostics: &mut Vec<TreeDiagnostic>,
    truncated: &mut bool,
    session_id: &SessionId,
    code: TreeDiagnosticCode,
) {
    if diagnostics.len() == MAX_SNAPSHOT_DIAGNOSTICS {
        *truncated = true;
        return;
    }
    diagnostics.push(TreeDiagnostic {
        session_id: session_id.clone(),
        code,
    });
}

/// One node, read out of the record the walk found for it.
///
/// Passed in here, so there is nothing to unwrap.
fn tree_node_from_record(record: &control_store::Record, parent_id: SessionId, depth: usize) -> TreeNode {
    let Configuration { name, .. } = &record.configuration;
    TreeNode {
        child_id: record.child_id.clone(),
        parent_id,
        name: name.as_str().to_owned(),
        mode: record.mode,
        state: record.state,
        generation: record.generation,
        depth,
        relationship_issue: None,
    }
}

#[cfg(test)]
mod tests;
