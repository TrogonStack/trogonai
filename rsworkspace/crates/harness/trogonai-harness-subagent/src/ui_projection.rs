//! What a UI is shown of a subagent tree.
//!
//! Two design points worth recording:

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use trogonai_harness_permissions::request::FileApprovalRequest;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{
    HistoryPage, InvalidSessionListLimit, ResumableSessionContinuation, SessionListScope, list_resumable_page,
};
use trogonai_harness_types::{BoundOperationId, HistoryTurn, SessionId, UnixMillis, WorkId};

use crate::approval_registry::{ApprovalPersistence, PendingRoute, Registry};
use crate::command::{Command, CommandInput, InspectInput, InspectSection};
use crate::communication::{
    ApprovalKind, ApprovalStatus, ApprovalSubject, ConsumerId, Delivery, DeliveryKind, DeliveryPayload, Ledger,
    Projection,
};
use crate::communication_manager::{self, DeliveryRoute};
use crate::configuration::Configuration;
use crate::event::Event;
use crate::lifecycle::{Mode, State};
use crate::manager::inspection::latest_work_failure;
use crate::manager::tree::{TreeCursor, TreeDiagnostic, TreeNode, TreeQuery, TreeRelationshipIssue, TreeSnapshot};
use crate::manager::{Context, Execution, FailureCode, Manager};
use crate::name::OperationId;
use crate::operation::OperationIdentitySource;
use crate::paging::PageLimit;
use crate::queue::{QueueStatus, QueuedMessage};
use crate::ui_projection_chat::LiveChildOwner;
use crate::{communication_store, control_store};

mod constants;

use constants::ACTIVE_QUEUE_STATUSES;
pub use constants::{
    CHILD_HISTORY_PAGE_LIMIT, CONSUMER_ID, MAX_ACTIVITY, MAX_APPROVALS, MAX_CHILD_HISTORY_PAGES, MAX_CHILD_MESSAGES,
    MAX_NODES, MAX_SUMMARY_BYTES, PENDING_APPROVAL_PAGE_LIMIT,
};

/// [`CONSUMER_ID`], as the bounded type a [`ConsumerCursor`](crate::communication::ConsumerCursor)
/// compares against.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "the reader name is a short constant with no NUL, inside the bound"
)]
pub fn consumer_id() -> ConsumerId {
    ConsumerId::new(CONSUMER_ID).expect("a reader name trogonai chose itself")
}

/// Why a projection could not read what it needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DegradedReason {
    /// The session is not there to be read.
    SessionUnavailable,
    /// What was there is not a record this reads.
    InvalidRecord,
    /// The record holds more than this will read.
    RecordTooLarge,
    /// The record is not reachable by a path this will follow.
    PathUnsafe,
    /// The store holding the record refused for some other reason.
    StoreFailure,
}

/// One thing a child reported doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// Where this sits in the order the child produced things.
    pub sequence: u64,
    /// Which revision of the record introduced it.
    pub revision: u64,
    /// When it happened.
    pub timestamp_ms: UnixMillis,
    /// What kind of delivery this is.
    pub kind: DeliveryKind,
    /// A bounded rendering of what it said.
    pub summary: String,
}

/// One thing somebody needs to answer, projected for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// What this approval is called.
    pub id: OperationId,
    /// What it is about.
    pub kind: ApprovalKind,
    /// Where it has got to.
    pub status: ApprovalStatus,
    /// A bounded rendering of what it asks.
    pub label: String,
    /// A bounded rendering of why, when there is one.
    pub explanation: Option<String>,
    /// The command it would run, unbounded, when it is a tool approval.
    pub command: Option<String>,
    /// What the repository's git config would make that command run, as the
    /// text a person reads under it, when the child was shown any.
    pub repository_git_programs: Option<String>,
    /// The file change it would make, when it is a file approval.
    pub file: Option<FileApprovalRequest>,
}

/// An approval, together with which child it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    /// The child the approval is about.
    pub child_id: SessionId,
    /// That child's name.
    pub child_name: String,
    /// The approval itself.
    pub request: Approval,
    /// A bounded rendering of the tool call it belongs to, when there is one.
    pub tool_arguments_preview: Option<String>,
}

/// One child in a projected tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// This child.
    pub child_id: SessionId,
    /// Its parent.
    pub parent_id: SessionId,
    /// What it is called.
    pub name: String,
    /// Whether it stops after one prompt.
    pub mode: Mode,
    /// What it is doing right now.
    pub state: State,
    /// Which generation of its record this reads.
    pub generation: u64,
    /// How far below the root it sits.
    pub depth: usize,
    /// Something wrong with its place in the tree, when there is something.
    pub relationship_issue: Option<TreeRelationshipIssue>,
    /// How it is set up, when its control record was readable.
    pub configuration: Option<Configuration>,
    /// Whether something other than this projection already owns it.
    pub external_busy: bool,
    /// How many deliveries this reader has not yet acknowledged.
    pub unread_count: usize,
    /// Whether `unread_count` was cut off before counting them all.
    pub unread_truncated: bool,
    /// The highest delivery sequence this reader has acknowledged.
    pub through_sequence: u64,
    /// Whether this reader's cursor no longer names a delivery still kept.
    pub stale: bool,
    /// Why this node's projection is degraded, when it is.
    pub degraded: Option<DegradedReason>,
    /// Why it failed, when it did.
    pub failure_reason: Option<String>,
    /// What it has reported doing, most recent last.
    pub activity: Vec<Activity>,
    /// What it is waiting to be answered on.
    pub approvals: Vec<Approval>,
}

/// A tree node, with nothing yet read from its ledger or its control record.
#[must_use]
pub fn init_node(tree_node: TreeNode, external_busy: bool) -> Node {
    Node {
        child_id: tree_node.child_id,
        parent_id: tree_node.parent_id,
        name: tree_node.name,
        mode: tree_node.mode,
        state: tree_node.state,
        generation: tree_node.generation,
        depth: tree_node.depth,
        relationship_issue: tree_node.relationship_issue,
        configuration: None,
        external_busy,
        unread_count: 0,
        unread_truncated: false,
        through_sequence: 0,
        stale: false,
        degraded: None,
        failure_reason: None,
        activity: Vec::new(),
        approvals: Vec::new(),
    }
}

/// Whether cancelling a child is something this projection can offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CancellationCapability {
    /// This projection may cancel it.
    Available,
    /// Something else already owns it, so only that owner may cancel it.
    ExternalOwner,
    /// There is nothing running to cancel.
    Inactive,
}

/// Whether cancelling this child is offered, and to whom.
#[must_use]
pub const fn cancellation_capability(state: State, external_busy: bool) -> CancellationCapability {
    if external_busy {
        return CancellationCapability::ExternalOwner;
    }
    match state {
        State::Queued | State::Running | State::AwaitingApproval | State::Interrupted => {
            CancellationCapability::Available
        }
        State::Idle | State::Completed | State::Failed | State::Cancelled | State::Archived => {
            CancellationCapability::Inactive
        }
    }
}

/// One bounded, owned projection of a subagent tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The tree's root.
    pub root_id: SessionId,
    /// Which revision of the tree this reads.
    pub revision: u64,
    /// Which revision of the approval registry this reads.
    pub approval_revision: u64,
    /// A change-detection signal over everything else in this snapshot.
    pub content_hash: u64,
    /// Whether the caller's cursor was stale and this restarted at the root.
    pub restart_required: bool,
    /// The nodes on this page.
    pub nodes: Vec<Node>,
    /// The pending approvals on this page.
    pub pending_approvals: Vec<PendingApproval>,
    /// How many pending approvals there are in total, across every page.
    pub pending_approval_total: usize,
    /// Where this page starts, among all pending approvals.
    pub pending_approval_offset: usize,
    /// Where the previous pending-approval page started, when there is one.
    pub pending_approval_previous_offset: Option<usize>,
    /// Where the next pending-approval page starts, when there is one.
    pub pending_approval_next_offset: Option<usize>,
    /// The cursor this page was requested at, when one was given.
    pub page_cursor: Option<String>,
    /// The cursor that reaches the next tree page, when there is one.
    pub next_cursor: Option<String>,
    /// Children this page could not say anything about.
    pub diagnostics: Vec<TreeDiagnostic>,
    /// Whether `diagnostics` was cut off before naming every one of them.
    pub diagnostics_truncated: bool,
}

/// A tree snapshot, or why one could not be built.
pub type LoadResult = Result<Snapshot, FailureCode>;

/// One session a caller could attach as a child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachCandidate {
    /// The session itself.
    pub session_id: SessionId,
    /// Its title, when it has one.
    pub title: Option<String>,
    /// Its workspace root, when it has one.
    pub workspace_root: Option<String>,
    /// A preview of its most recent turn, when it has one.
    pub preview: Option<String>,
    /// When it was last written to.
    pub updated_at_ms: UnixMillis,
    /// How many turns are in its history.
    pub history_len: usize,
    /// Whether it already has a subagent control record.
    pub control_present: bool,
    /// Its current parent, when it has a control record and a parent.
    pub parent_id: Option<SessionId>,
    /// What it is doing, when it has a control record.
    pub state: Option<State>,
    /// Which generation of its control record this reads.
    pub generation: u64,
    /// Whether something other than this projection already owns it.
    pub external_busy: bool,
    /// Whether it may be attached.
    pub eligible: bool,
    /// Why its control record could not be read, when it could not.
    pub failure: Option<FailureCode>,
}

impl AttachCandidate {
    /// Which relationship action attaching this candidate under `root_id`
    /// would be.
    #[must_use]
    pub fn relationship_action(&self, root_id: &SessionId) -> crate::command::RelationshipAction {
        let Some(parent_id) = &self.parent_id else {
            return crate::command::RelationshipAction::Attach;
        };
        if parent_id == root_id {
            crate::command::RelationshipAction::Detach
        } else {
            crate::command::RelationshipAction::Reparent
        }
    }

    /// Whether this candidate is already doing something.
    #[must_use]
    pub const fn busy(&self) -> bool {
        if self.external_busy {
            return true;
        }
        matches!(
            self.state,
            Some(State::Queued | State::Running | State::AwaitingApproval)
        )
    }
}

/// One page of attach candidates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachPage {
    /// The candidates on this page.
    pub candidates: Vec<AttachCandidate>,
    /// Whether there is another page after this one.
    pub has_more: bool,
}

/// Who a queued turn came from, projected without its content.
///
/// Pure provenance association. Message content is intentionally absent from
/// this contract, so equal prompts cannot influence source identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnSource {
    /// This turn has no source to speak of, such as a compacted summary.
    NotApplicable,
    /// A person typed it.
    OrdinaryHuman,
    /// A manager-issued operation delivered it.
    ManagerSource {
        /// The session that produced it, when this projection still knows
        /// which one that was.
        source_id: Option<SessionId>,
        /// Who that session's identity says asked for it.
        identity_source: Option<OperationIdentitySource>,
    },
    /// This turn's work id does not resolve to anything this projection can
    /// name.
    Unavailable,
}

/// Resolves what a history turn's work id says about where it came from.
#[must_use]
pub fn resolve_turn_source(work_id: Option<&WorkId>, messages: &[QueuedMessage]) -> TurnSource {
    let Some(work_id) = work_id else {
        return TurnSource::OrdinaryHuman;
    };
    for message in messages {
        if message.id.as_str() == work_id.as_str() {
            let identity_source =
                BoundOperationId::parse(message.id.as_str()).map(|bound| OperationIdentitySource::from(bound.source()));
            return TurnSource::ManagerSource {
                source_id: Some(message.source_id.clone()),
                identity_source,
            };
        }
    }
    if let Some(bound) = BoundOperationId::parse(work_id.as_str()) {
        return TurnSource::ManagerSource {
            source_id: None,
            identity_source: Some(OperationIdentitySource::from(bound.source())),
        };
    }
    TurnSource::Unavailable
}

/// Resolves the source of every turn in `turns`, in order.
#[must_use]
pub fn project_turn_sources(turns: &[HistoryTurn], messages: &[QueuedMessage]) -> Vec<TurnSource> {
    turns
        .iter()
        .map(|turn| {
            if matches!(turn, HistoryTurn::CompactedSummary(_)) {
                TurnSource::NotApplicable
            } else {
                resolve_turn_source(trogonai_harness_session::history_turn_work_id(turn), messages)
            }
        })
        .collect()
}

/// One bounded page of a child's history, with each turn's source resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildChatPage {
    /// The history page itself.
    pub history: HistoryPage,
    /// Where each turn in `history` came from, in the same order.
    pub sources: Vec<TurnSource>,
}

/// Fixed-size owned page window. Pages are oldest-to-newest. Loading farther
/// back evicts from the newer edge; returning to the live edge reloads the
/// authoritative newest page rather than retaining a second history source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChildChatPageCache {
    pages: Vec<ChildChatPage>,
    has_newest: bool,
}

impl ChildChatPageCache {
    /// An empty cache.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pages: Vec::new(),
            has_newest: false,
        }
    }

    /// The pages this cache holds, oldest first.
    #[must_use]
    pub fn pages(&self) -> &[ChildChatPage] {
        &self.pages
    }

    /// Whether the newest page in this cache is the authoritative live page.
    #[must_use]
    pub const fn has_newest(&self) -> bool {
        self.has_newest
    }

    /// Empties the cache.
    pub fn clear(&mut self) {
        self.pages.clear();
        self.has_newest = false;
    }

    /// Replaces the whole cache with a freshly loaded newest page.
    pub fn reset_newest(&mut self, page: ChildChatPage) {
        self.clear();
        self.pages.push(page);
        self.has_newest = true;
    }

    /// Replaces the current newest page in place, if there is one.
    ///
    /// Does nothing when the cache does not currently hold the authoritative
    /// newest page: there is nothing here that `page` may correctly replace.
    pub fn replace_newest(&mut self, page: ChildChatPage) {
        if !self.has_newest {
            return;
        }
        let Some(last) = self.pages.last_mut() else {
            return;
        };
        *last = page;
    }

    /// Adds a page older than every page currently held, evicting the newest
    /// page once the cache is full.
    pub fn add_older(&mut self, page: ChildChatPage) {
        self.pages.insert(0, page);
        if self.pages.len() <= MAX_CHILD_HISTORY_PAGES {
            return;
        }
        self.pages.pop();
        self.has_newest = false;
    }

    /// The cursor that reaches the page older than every page held, when
    /// there is one.
    #[must_use]
    pub fn older_cursor(&self) -> Option<&str> {
        self.pages.first().and_then(|page| page.history.next_cursor.as_deref())
    }
}

/// A queued turn not yet reflected in history, projected for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildMessage {
    /// What this message is called.
    pub id: OperationId,
    /// The session that queued it.
    pub source_id: SessionId,
    /// Who that session's identity says asked for it, when it resolves.
    pub identity_source: Option<OperationIdentitySource>,
    /// What it says.
    pub content: String,
    /// Where it has got to.
    pub status: QueueStatus,
    /// When it was queued.
    pub created_at_ms: UnixMillis,
}

/// Why a child chat could not be loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChildUnavailable {
    /// There is no such child.
    NotFound,
    /// Its record could not be read.
    Unreadable,
    /// What was there is not a record this reads.
    Invalid,
    /// The store holding it refused for some other reason.
    StoreFailure,
}

/// Copies `text`, cut to [`MAX_SUMMARY_BYTES`] on a character boundary.
///
/// A Rust [`String`] must stay valid UTF-8, so this backs off to the nearest earlier character
/// boundary instead of ever producing one that is not.
#[must_use]
pub fn dupe_bounded(text: &str) -> String {
    trogonai_harness_text::boundary::prefix_by_bytes(text, MAX_SUMMARY_BYTES).to_owned()
}

/// Whether any turn in `turns` was raised by `work_id`.
#[must_use]
pub fn history_contains_work_id(turns: &[HistoryTurn], work_id: &str) -> bool {
    turns
        .iter()
        .any(|turn| trogonai_harness_session::history_turn_work_id(turn).is_some_and(|id| id.as_str() == work_id))
}

/// Projects the queued messages not yet folded into `turns`, bounded to
/// [`MAX_CHILD_MESSAGES`] and kept newest-first among the active ones.
#[must_use]
pub fn project_child_messages(turns: &[HistoryTurn], messages: &[QueuedMessage]) -> Vec<ChildMessage> {
    let is_active = |message: &QueuedMessage| ACTIVE_QUEUE_STATUSES.contains(&message.status);
    let is_relevant =
        |message: &&QueuedMessage| !history_contains_work_id(turns, message.id.as_str()) && is_active(message);
    let active_count = messages.iter().filter(is_relevant).count();
    let keep = active_count.min(MAX_CHILD_MESSAGES);
    let mut skip = active_count - keep;
    let mut projected = Vec::with_capacity(keep);
    for message in messages.iter().filter(is_relevant) {
        if skip > 0 {
            skip -= 1;
            continue;
        }
        let identity_source =
            BoundOperationId::parse(message.id.as_str()).map(|bound| OperationIdentitySource::from(bound.source()));
        projected.push(ChildMessage {
            id: message.id.clone(),
            source_id: message.source_id.clone(),
            identity_source,
            content: message.content.clone(),
            status: message.status,
            created_at_ms: message.created_at_ms,
        });
    }
    projected
}

/// Whether `delivery` belongs to the work currently live, so it should be
/// shown by the live presentation instead of the activity feed.
#[must_use]
pub fn delivery_matches_work(delivery: &Delivery, work_id: Option<&str>) -> bool {
    let Some(expected) = work_id else {
        return false;
    };
    delivery
        .work_id
        .as_ref()
        .is_some_and(|actual| actual.as_str() == expected)
}

/// A bounded rendering of what a delivery's payload says.
#[must_use]
pub fn activity_summary(payload: &DeliveryPayload) -> String {
    match payload {
        DeliveryPayload::Message(content) | DeliveryPayload::Approval(content) => dupe_bounded(content.as_str()),
        DeliveryPayload::Milestone(name) => dupe_bounded(name.as_str()),
        DeliveryPayload::Terminal(state) => format!("state: {}", state.label()),
        DeliveryPayload::Interval { state, coalesced_ticks } => {
            format!("state: {} ({coalesced_ticks} coalesced updates)", state.label())
        }
        DeliveryPayload::ToolActivity(activity) => format!(
            "{}: {}",
            trogonai_harness_text::boundary::prefix_by_bytes(activity.tool_name.as_str(), MAX_SUMMARY_BYTES),
            activity.phase.label()
        ),
    }
}

/// The reason a child's most recent failed work still stands behind, when it
/// has not been superseded by a later completion, cancellation, or interruption.
#[must_use]
pub fn clone_latest_failure_reason(events: &[Event]) -> Option<String> {
    latest_work_failure(events).map(|failure| failure.reason.to_string())
}

/// Projects one approval for display.
#[must_use]
pub fn project_approval(approval: &crate::communication::Approval) -> Approval {
    let (kind, command, repository_git_programs, file) = match &approval.subject {
        ApprovalSubject::Tool {
            command,
            repository_git_programs,
            file,
            ..
        } => (
            ApprovalKind::Tool,
            command.as_ref().map(|value| value.as_str().to_owned()),
            repository_git_programs.as_ref().map(|value| value.as_str().to_owned()),
            file.clone(),
        ),
        ApprovalSubject::Relationship(_) => (ApprovalKind::Relationship, None, None, None),
    };
    Approval {
        id: approval.id.clone(),
        kind,
        status: approval.resolution.status(),
        label: dupe_bounded(approval.label.as_str()),
        explanation: approval.explanation.as_ref().map(|value| dupe_bounded(value.as_str())),
        command,
        repository_git_programs,
        file,
    }
}

fn map_child_store_error(error: &trogonai_harness_session::child_store::ChildStoreError) -> DegradedReason {
    match error {
        trogonai_harness_session::child_store::ChildStoreError::PathUnsafe => DegradedReason::PathUnsafe,
        _ => DegradedReason::StoreFailure,
    }
}

/// Maps a subagent control load failure to the reason a projection would show
/// for it.
#[must_use]
pub fn map_control_load_error(error: &control_store::LoadError) -> DegradedReason {
    match error {
        control_store::LoadError::NotFound => DegradedReason::SessionUnavailable,
        control_store::LoadError::Invalid | control_store::LoadError::UnsupportedSchema(_) => {
            DegradedReason::InvalidRecord
        }
        control_store::LoadError::TooLarge => DegradedReason::RecordTooLarge,
        control_store::LoadError::Child(child) => map_child_store_error(child),
    }
}

/// Maps a communication ledger load failure to the reason a projection would
/// show for it.
#[must_use]
pub fn map_load_error(error: &communication_store::LoadError) -> DegradedReason {
    match error {
        communication_store::LoadError::NotFound => DegradedReason::SessionUnavailable,
        communication_store::LoadError::Invalid | communication_store::LoadError::UnsupportedSchema(_) => {
            DegradedReason::InvalidRecord
        }
        communication_store::LoadError::TooLarge => DegradedReason::RecordTooLarge,
        communication_store::LoadError::Child(child) => map_child_store_error(child),
    }
}

/// Maps a subagent control open failure to the reason a projection would
/// show for it.
#[must_use]
pub fn map_open_error(error: &SubagentControlError) -> DegradedReason {
    match error {
        SubagentControlError::Open(SessionOpenError::NotFound) | SubagentControlError::Candidate(_) => {
            DegradedReason::SessionUnavailable
        }
        SubagentControlError::Open(SessionOpenError::PathUnsafe | SessionOpenError::PermissionsUnsupported) => {
            DegradedReason::PathUnsafe
        }
        SubagentControlError::ChildStore(child) => map_child_store_error(child),
        SubagentControlError::Open(SessionOpenError::AlreadyExists | SessionOpenError::Host(_))
        | SubagentControlError::StoreUnavailable => DegradedReason::StoreFailure,
    }
}

/// The sequence this projection's own cursor has acknowledged against
/// `target_id`, or `0` when it has never acknowledged one.
#[must_use]
pub fn acknowledged_sequence(ledger: &Ledger, target_id: &SessionId) -> u64 {
    ledger
        .cursors()
        .iter()
        .find(|cursor| {
            cursor.projection == Projection::Human
                && cursor.consumer_id == consumer_id()
                && cursor.target_id == *target_id
        })
        .map_or(0, |cursor| cursor.acknowledged_sequence)
}

/// Whether this projection's own cursor against `target_id` is stale.
///
/// Falls back to whether retention has already outrun where the cursor would
/// sit when there is no cursor to ask, since a reader who has never
/// acknowledged anything is exactly as stale as retention says it is.
#[must_use]
pub fn cursor_stale(ledger: &Ledger, target_id: &SessionId) -> bool {
    ledger
        .cursors()
        .iter()
        .find(|cursor| {
            cursor.projection == Projection::Human
                && cursor.consumer_id == consumer_id()
                && cursor.target_id == *target_id
        })
        .map_or_else(
            || ledger.retention_gap_through(target_id, Projection::Human) != 0,
            |cursor| cursor.stale,
        )
}

/// Fills in everything a node's projection reads from its ledger: staleness,
/// unread bookkeeping, and the bounded activity and pending-approval slices.
pub fn project_ledger(node: &mut Node, ledger: &Ledger, target_id: &SessionId) {
    let acknowledged = acknowledged_sequence(ledger, target_id);
    node.stale = cursor_stale(ledger, target_id);

    let relevant: Vec<&Delivery> = ledger
        .deliveries()
        .iter()
        .filter(|delivery| delivery.target_id == *target_id)
        .collect();
    let unread_count = relevant
        .iter()
        .filter(|delivery| delivery.sequence > acknowledged)
        .count();
    node.unread_count = unread_count.min(MAX_ACTIVITY);
    node.unread_truncated = unread_count > MAX_ACTIVITY;
    let latest_sequence = relevant.last().map_or(0, |delivery| delivery.sequence);
    node.through_sequence = latest_sequence.max(ledger.retention_gap_through(target_id, Projection::Human));

    let activity_start = relevant.len().saturating_sub(MAX_ACTIVITY);
    node.activity = relevant[activity_start..]
        .iter()
        .copied()
        .map(|delivery| Activity {
            sequence: delivery.sequence,
            revision: delivery.revision,
            timestamp_ms: delivery.timestamp_ms,
            kind: delivery.payload.kind(),
            summary: activity_summary(&delivery.payload),
        })
        .collect();

    let pending: Vec<&crate::communication::Approval> = ledger
        .approvals()
        .iter()
        .filter(|approval| approval.resolution.status() == ApprovalStatus::Pending && approval.root_id == *target_id)
        .collect();
    let approval_start = pending.len().saturating_sub(MAX_APPROVALS);
    node.approvals = pending[approval_start..]
        .iter()
        .copied()
        .map(project_approval)
        .collect();
}

/// One tree row, as of now: its place and state from the manager's tree, its
/// control record when its capability could be opened and read, and its
/// ledger when a record has ever been written for it.
///
/// Nothing here fails outward. A capability, control record, or ledger that
/// cannot be read leaves the node [`DegradedReason`]-marked instead, because a
/// tree that cannot say why one of its rows is unreadable is worse than one
/// that says so plainly.
pub async fn project_node<E>(
    sessions: &SessionStore,
    root_id: &SessionId,
    owner: Option<&dyn LiveChildOwner<E>>,
    tree_node: TreeNode,
) -> Node {
    let child_id = tree_node.child_id.clone();
    let mut node = init_node(tree_node, owner.is_some_and(|owner| owner.external_busy(&child_id)));

    let mut capability = match sessions.open_subagent_control_read_only(&child_id).await {
        Ok(capability) => capability,
        Err(error) => {
            node.degraded = Some(map_open_error(&error));
            return node;
        }
    };

    let record = match control_store::Store::new(&mut capability, child_id.clone())
        .load()
        .await
    {
        Ok(record) => record,
        Err(error) => {
            node.degraded = Some(map_control_load_error(&error));
            return node;
        }
    };
    node.configuration = Some(record.configuration);
    node.failure_reason = clone_latest_failure_reason(&record.events);

    let ledger = match communication_store::Store::new(&mut capability, child_id.clone())
        .load_optional()
        .await
    {
        Ok(ledger) => ledger,
        Err(error) => {
            node.degraded = Some(map_load_error(&error));
            return node;
        }
    };
    let Some(ledger) = ledger else {
        return node;
    };
    project_ledger(&mut node, &ledger, root_id);
    node
}

/// One bounded page of the approvals still waiting on somebody, and how much
/// more there is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApprovalProjection {
    /// The generation the registry was at when this was taken.
    pub revision: u64,
    /// How many approvals are waiting in all.
    pub total: usize,
    /// Where in that list this page starts.
    pub offset: usize,
    /// Where the page before this one starts, when there is one.
    pub previous_offset: Option<usize>,
    /// Where the page after this one starts, when there is one.
    pub next_offset: Option<usize>,
    /// The approvals on this page a reader could open.
    pub approvals: Vec<PendingApproval>,
}

/// A page of the approvals still waiting on somebody, projected from the
/// registry's routing identity and each approval's own ledger.
///
/// Without a registry there is nothing waiting: an empty page, at revision
/// zero. A route whose ledger, approval, or ownership no longer lines up is
/// silently left off the page rather than surfaced as an error, because a
/// route can outlive the approval it pointed to.
pub async fn project_pending_approvals<P: ApprovalPersistence>(
    sessions: &SessionStore,
    registry: Option<&Registry<P>>,
    root_id: &SessionId,
    offset: usize,
) -> PendingApprovalProjection {
    let Some(registry) = registry else {
        return PendingApprovalProjection {
            revision: 0,
            total: 0,
            offset: 0,
            previous_offset: None,
            next_offset: None,
            approvals: Vec::new(),
        };
    };
    let routes = registry.pending_routes(offset, PENDING_APPROVAL_PAGE_LIMIT);
    let mut approvals = Vec::with_capacity(routes.routes.len());
    for route in &routes.routes {
        if let Some(approval) = project_pending_approval(sessions, root_id, route).await {
            approvals.push(approval);
        }
    }
    PendingApprovalProjection {
        revision: routes.revision,
        total: routes.total,
        offset: routes.offset,
        previous_offset: routes.previous_offset,
        next_offset: routes.next_offset,
        approvals,
    }
}

async fn project_pending_approval(
    sessions: &SessionStore,
    root_id: &SessionId,
    route: &PendingRoute,
) -> Option<PendingApproval> {
    let mut capability = sessions.open_subagent_control_read_only(&route.child_id).await.ok()?;

    let ledger = communication_store::Store::new(&mut capability, route.child_id.clone())
        .load_optional()
        .await
        .ok()??;
    let approval = ledger
        .approvals()
        .iter()
        .find(|approval| approval.id == route.request_id)?;
    if approval.resolution.status() != ApprovalStatus::Pending
        || approval.child_id != route.child_id
        || approval.root_id != *root_id
    {
        return None;
    }

    let child_name = match control_store::Store::new(&mut capability, route.child_id.clone())
        .load()
        .await
    {
        Ok(record) => record.configuration.name.to_string(),
        Err(_) => route.child_id.as_str().to_owned(),
    };

    Some(PendingApproval {
        child_id: route.child_id.clone(),
        child_name,
        request: project_approval(approval),
        tool_arguments_preview: route.tool_arguments_preview.clone(),
    })
}

/// Marks everything up to `through_sequence` read, for this reader against
/// `root_id`'s view of `child_id`'s deliveries.
///
/// A sequence of `0` means nothing has been read yet, so there is nothing to
/// acknowledge; every other value is written through to the child's record.
///
/// # Errors
///
/// Whatever locking or saving the child's communication record refused.
pub async fn acknowledge(
    sessions: &SessionStore,
    host: &SessionHost<'_>,
    root_id: &SessionId,
    child_id: &SessionId,
    through_sequence: u64,
) -> Result<(), communication_manager::Error> {
    if through_sequence == 0 {
        return Ok(());
    }
    let manager = communication_manager::Manager::new(sessions);
    manager
        .acknowledge(
            host,
            DeliveryRoute {
                owner_session_id: child_id,
                consumer_id: &consumer_id(),
                target_session_id: root_id,
            },
            through_sequence,
        )
        .await
}

/// Builds a bounded, owned tree projection against one set of sessions.
///
/// Fixes `sessions` at construction the way [`LiveChildOwner`]'s sibling loader,
/// [`ChildChatLoader`](crate::ui_projection_chat::ChildChatLoader), fixes it, so
/// `load`/`load_page` do not carry it as a call-by-call parameter.
pub struct Loader<'sessions> {
    sessions: &'sessions SessionStore,
}

impl<'sessions> Loader<'sessions> {
    /// A loader over `sessions`.
    #[must_use]
    pub fn new(sessions: &'sessions SessionStore) -> Self {
        Self { sessions }
    }

    /// Builds one bounded, owned projection from authoritative manager,
    /// communication, and approval state. No transcript is opened.
    pub async fn load<P: ApprovalPersistence, E>(
        &self,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        owner: Option<&dyn LiveChildOwner<E>>,
        registry: Option<&Registry<P>>,
    ) -> LoadResult {
        self.load_page(host, root_id, owner, registry, None, None).await
    }

    /// Builds one bounded page. A stale cursor restarts at the authoritative
    /// root, where the manager resolves the page containing the immutable
    /// anchor.
    pub async fn load_page<P: ApprovalPersistence, E>(
        &self,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        owner: Option<&dyn LiveChildOwner<E>>,
        registry: Option<&Registry<P>>,
        cursor: Option<&TreeCursor>,
        anchor_id: Option<&SessionId>,
    ) -> LoadResult {
        let tree_limit = PageLimit::MAX;
        self.load_page_with_tree_limit(host, root_id, owner, registry, cursor, anchor_id, tree_limit)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn load_page_with_tree_limit<P: ApprovalPersistence, E>(
        &self,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        owner: Option<&dyn LiveChildOwner<E>>,
        registry: Option<&Registry<P>>,
        cursor: Option<&TreeCursor>,
        anchor_id: Option<&SessionId>,
        tree_limit: PageLimit,
    ) -> LoadResult {
        let manager = Manager::new(self.sessions);
        let query = TreeQuery {
            root_id: root_id.clone(),
            cursor: cursor.cloned(),
            anchor_id: None,
            limit: tree_limit,
        };
        let mut restarted = false;
        let mut tree = match manager.snapshot(host, &query).await {
            Ok(tree) => tree,
            Err(failure) => return Err(failure.code),
        };
        if tree.restart_required {
            restarted = true;
            let restart_query = TreeQuery {
                root_id: root_id.clone(),
                cursor: None,
                anchor_id: anchor_id.cloned(),
                limit: tree_limit,
            };
            tree = match manager.snapshot(host, &restart_query).await {
                Ok(tree) => tree,
                Err(failure) => return Err(failure.code),
            };
        }
        if tree.restart_required {
            return Err(FailureCode::GraphChanged);
        }
        self.project_tree_page(root_id, owner, registry, tree, restarted).await
    }

    /// Projects one tree page, together with the pending approvals a caller
    /// gets for free alongside it.
    async fn project_tree_page<P: ApprovalPersistence, E>(
        &self,
        root_id: &SessionId,
        owner: Option<&dyn LiveChildOwner<E>>,
        registry: Option<&Registry<P>>,
        tree: TreeSnapshot,
        restarted: bool,
    ) -> LoadResult {
        let pending = project_pending_approvals(self.sessions, registry, root_id, 0).await;
        let mut nodes = Vec::with_capacity(tree.nodes.len());
        for tree_node in tree.nodes {
            nodes.push(project_node(self.sessions, root_id, owner, tree_node).await);
        }
        let content_hash = snapshot_content_hash(
            &tree.root_id,
            tree.revision,
            &nodes,
            &pending.approvals,
            pending.revision,
            pending.total,
            pending.offset,
            tree.page_cursor.as_ref(),
            restarted,
            &tree.diagnostics,
            tree.diagnostics_truncated,
        );
        Ok(Snapshot {
            root_id: tree.root_id,
            revision: tree.revision,
            approval_revision: pending.revision,
            content_hash,
            restart_required: restarted,
            nodes,
            pending_approvals: pending.approvals,
            pending_approval_total: pending.total,
            pending_approval_offset: pending.offset,
            pending_approval_previous_offset: pending.previous_offset,
            pending_approval_next_offset: pending.next_offset,
            page_cursor: tree.page_cursor.map(|cursor| cursor.as_str().to_owned()),
            next_cursor: tree.next_cursor.map(|cursor| cursor.as_str().to_owned()),
            diagnostics: tree.diagnostics,
            diagnostics_truncated: tree.diagnostics_truncated,
        })
    }

    /// Projects the canonical profile-visible resume discovery page into
    /// attach eligibility. Relationship and lifecycle labels come from
    /// manager inspect; the UI never infers or mutates a control record.
    ///
    /// # Errors
    ///
    /// [`InvalidSessionListLimit`] when the store's own resume page limit is
    /// out of bounds.
    pub async fn load_attach_page<E>(
        &self,
        host: &SessionHost<'_>,
        root_id: &SessionId,
        owner: Option<&dyn LiveChildOwner<E>>,
        continuation: Option<ResumableSessionContinuation>,
    ) -> Result<AttachPage, InvalidSessionListLimit> {
        let page = list_resumable_page(
            self.sessions,
            SessionListScope::AllWorkspaces,
            continuation,
            Some(root_id.clone()),
            host,
        )
        .await?;
        let mut candidates = Vec::with_capacity(page.summaries.len());
        for summary in page.summaries {
            candidates.push(project_attach_candidate(self.sessions, host, root_id, owner, summary).await);
        }
        Ok(AttachPage {
            candidates,
            has_more: page.has_more,
        })
    }
}

/// Projects one resumable session summary into an [`AttachCandidate`].
async fn project_attach_candidate<E>(
    sessions: &SessionStore,
    host: &SessionHost<'_>,
    root_id: &SessionId,
    owner: Option<&dyn LiveChildOwner<E>>,
    summary: trogonai_harness_session::SessionSummary,
) -> AttachCandidate {
    let mut candidate = AttachCandidate {
        session_id: summary.id.clone(),
        title: summary.title,
        workspace_root: summary.workspace_root.map(|root| root.as_str().to_owned()),
        preview: summary.preview,
        updated_at_ms: summary.updated_at_ms,
        history_len: summary.history_len,
        control_present: false,
        parent_id: None,
        state: None,
        generation: 0,
        external_busy: owner.is_some_and(|owner| owner.external_busy(&summary.id)),
        eligible: true,
        failure: None,
    };

    let manager = Manager::new(sessions);
    let Ok(command) = Command::validated(CommandInput {
        inspect: Some(InspectInput {
            id: Some(summary.id.as_str().to_owned()),
            sections: vec![InspectSection::Status, InspectSection::Relationship],
            ..InspectInput::default()
        }),
        ..CommandInput::default()
    }) else {
        candidate.failure = Some(FailureCode::InvalidState);
        candidate.eligible = false;
        return candidate;
    };
    let context = Context::new(root_id.clone(), UnixMillis::new(0));
    match manager.execute(host, &command, &context).await {
        Ok(Execution::Inspection(inspection)) => {
            candidate.control_present = true;
            candidate.state = inspection.status;
            candidate.generation = inspection.generation;
            candidate.parent_id = inspection.parent_id;
        }
        Ok(Execution::Receipt(_)) => unreachable!("an inspection asked for a receipt"),
        Err(failure) => {
            if failure.code != FailureCode::ControlNotFound {
                candidate.failure = Some(failure.code);
                candidate.eligible = false;
            }
        }
    }
    if candidate.busy() {
        candidate.eligible = false;
    }
    candidate
}

/// A fast, non-cryptographic change-detection signal over everything a
/// [`Snapshot`] carries.
#[allow(clippy::too_many_arguments)]
fn snapshot_content_hash(
    root_id: &SessionId,
    revision: u64,
    nodes: &[Node],
    pending_approvals: &[PendingApproval],
    approval_revision: u64,
    pending_approval_total: usize,
    pending_approval_offset: usize,
    page_cursor: Option<&TreeCursor>,
    restarted: bool,
    diagnostics: &[TreeDiagnostic],
    diagnostics_truncated: bool,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    root_id.hash(&mut hasher);
    revision.hash(&mut hasher);
    approval_revision.hash(&mut hasher);
    pending_approval_total.hash(&mut hasher);
    pending_approval_offset.hash(&mut hasher);
    restarted.hash(&mut hasher);
    if let Some(cursor) = page_cursor {
        cursor.hash(&mut hasher);
    }
    for node in nodes {
        node.child_id.hash(&mut hasher);
        node.parent_id.hash(&mut hasher);
        node.name.hash(&mut hasher);
        node.mode.hash(&mut hasher);
        node.state.hash(&mut hasher);
        node.generation.hash(&mut hasher);
        node.depth.hash(&mut hasher);
        node.relationship_issue.hash(&mut hasher);
        if let Some(configuration) = &node.configuration {
            configuration.name.hash(&mut hasher);
            configuration.model.hash(&mut hasher);
            configuration.effort.hash(&mut hasher);
            configuration.permission_mode.label().hash(&mut hasher);
            configuration.notifications.terminal.completed.hash(&mut hasher);
            configuration.notifications.terminal.failed.hash(&mut hasher);
            configuration.notifications.terminal.cancelled.hash(&mut hasher);
            configuration.notifications.milestones.hash(&mut hasher);
            configuration.notifications.report_interval_ms.hash(&mut hasher);
            configuration.notifications.report_duration_ms.hash(&mut hasher);
            configuration.notifications.stop_conditions.hash(&mut hasher);
        }
        node.external_busy.hash(&mut hasher);
        node.unread_count.hash(&mut hasher);
        node.unread_truncated.hash(&mut hasher);
        node.through_sequence.hash(&mut hasher);
        node.stale.hash(&mut hasher);
        node.degraded.hash(&mut hasher);
        node.failure_reason.hash(&mut hasher);
        for activity in &node.activity {
            activity.sequence.hash(&mut hasher);
            activity.revision.hash(&mut hasher);
            activity.kind.hash(&mut hasher);
            activity.summary.hash(&mut hasher);
        }
        for approval in &node.approvals {
            approval.id.hash(&mut hasher);
            approval.kind.hash(&mut hasher);
            approval.status.hash(&mut hasher);
            approval.label.hash(&mut hasher);
            approval.explanation.hash(&mut hasher);
            approval.command.hash(&mut hasher);
            format!("{:?}", approval.file).hash(&mut hasher);
        }
    }
    for approval in pending_approvals {
        approval.child_id.hash(&mut hasher);
        approval.child_name.hash(&mut hasher);
        approval.request.id.hash(&mut hasher);
        approval.request.kind.hash(&mut hasher);
        approval.request.status.hash(&mut hasher);
        approval.request.label.hash(&mut hasher);
        approval.request.explanation.hash(&mut hasher);
        approval.request.command.hash(&mut hasher);
        format!("{:?}", approval.request.file).hash(&mut hasher);
        approval.tool_arguments_preview.hash(&mut hasher);
    }
    for diagnostic in diagnostics {
        diagnostic.session_id.hash(&mut hasher);
        diagnostic.code.hash(&mut hasher);
    }
    diagnostics_truncated.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests;
