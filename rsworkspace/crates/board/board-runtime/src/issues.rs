use crate::lookup_index::{Lookups, component, posted, sequence};
pub mod artifacts;
pub mod catalog;
pub mod cloning;
pub mod deletion;
mod duplicates;
pub mod forms;
mod shared;
mod status_history;
pub mod suggestions;
pub mod transfers;
pub mod work;
mod work_artifacts;
use crate::{
    Family, Store,
    access::{AccessError, Caller},
    issue_relationships::{BoardCallers, IssueRef, OneBoard},
};
use anyhow::{Context, Result, ensure};
use board_domain::issue_catalog::{Catalog, CatalogKind, Definition};
use board_domain::{
    board::{AccessContext, Board, ChannelPath, Permission},
    issue::{Issue, IssueChange, IssueError, IssueStatus, NewIssue},
    thread::{Content, ThreadAction, ThreadCommand, ThreadError, ThreadEvent},
};
#[derive(Debug, Clone)]
pub(crate) enum LedgerEvent {
    Deleted(deletion::DeletedIssue),
    Transfer(Box<transfers::TransferEvent>),
    Suggestion(Box<suggestions::SuggestionEvent>),
    Issue(Box<IssueEvent>),
    Catalog(catalog::CatalogEvent),
}
impl trogon_decider_runtime::EventIdentity for LedgerEvent {}
impl EventType for LedgerEvent {
    type Error = std::convert::Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self {
            Self::Deleted(_) => Ok("issue.deleted"),
            Self::Issue(issue) => issue.event_type(),
            Self::Transfer(e) => Ok(e.kind()),
            Self::Suggestion(_) => Ok("issue.suggestion_changed"),
            Self::Catalog(_) => Ok("issue.metadata_changed"),
        }
    }
}
impl EventEncode for LedgerEvent {
    type Error = serde_json::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::Deleted(e) => serde_json::to_vec(e),
            Self::Issue(e) => e.encode(),
            Self::Transfer(e) => serde_json::to_vec(e),
            Self::Suggestion(e) => serde_json::to_vec(e),
            Self::Catalog(e) => serde_json::to_vec(e),
        }
    }
}
impl EventDecode for LedgerEvent {
    type Error = IssueEventDecodeError;
    fn decode(stored: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if stored.event_type == "issue.deleted" {
            return Ok(EventDecodeOutcome::Decoded(Self::Deleted(serde_json::from_slice(
                stored.payload,
            )?)));
        }
        if matches!(
            stored.event_type,
            "issue.transferred_in" | "issue.transferred_out" | "issue.suggestion_transferred"
        ) {
            let event: transfers::TransferEvent = serde_json::from_slice(stored.payload)?;
            if event.kind() != stored.event_type {
                return Err(Self::Error::TypeMismatch);
            }
            return Ok(EventDecodeOutcome::Decoded(Self::Transfer(Box::new(event))));
        }
        if stored.event_type == "issue.suggestion_changed" {
            return Ok(EventDecodeOutcome::Decoded(Self::Suggestion(serde_json::from_slice(
                stored.payload,
            )?)));
        }
        if stored.event_type == "issue.metadata_changed" {
            return Ok(EventDecodeOutcome::Decoded(Self::Catalog(serde_json::from_slice(
                stored.payload,
            )?)));
        }
        Ok(match IssueEvent::decode(stored)? {
            EventDecodeOutcome::Decoded(e) => EventDecodeOutcome::Decoded(Self::Issue(Box::new(e))),
            EventDecodeOutcome::Skipped => EventDecodeOutcome::Skipped,
        })
    }
}

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub(crate) enum IssueEventDecodeError {
    #[error("stored event type and payload differ")]
    TypeMismatch,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    time::{SystemTime, UNIX_EPOCH},
};
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, WritePrecondition,
};
use trogon_decider_runtime::{ConflictRetryLimit, Headers, ReadFrom, ReadStreamRequest, StreamRead};

mod constants;
use constants::STREAM;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Receipt {
    key: String,
    fingerprint: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct IssueEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) status_change: Option<board_domain::issue_status::StatusChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work: Option<Box<work::LinkedWork>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval: Option<Box<suggestions::SuggestionEvent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) duplicate_change: Option<DuplicateChange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    uploads: Vec<board_domain::issue_form::Upload>,
    pub issue: Issue,
    pub actor: String,
    kind: Kind,
    receipt: Option<Receipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DuplicateChange {
    pub previous: Option<String>,
    pub current: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Created,
    Updated,
    Closed,
    Reopened,
    StatusChanged,
}

impl IssueEvent {
    pub(crate) fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Created => "issue.created",
            Kind::Updated => "issue.updated",
            Kind::Closed => "issue.closed",
            Kind::Reopened => "issue.reopened",
            Kind::StatusChanged => "issue.status_changed",
        }
    }
}
impl EventType for IssueEvent {
    type Error = Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(self.kind())
    }
}
impl EventEncode for IssueEvent {
    type Error = serde_json::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}
impl EventDecode for IssueEvent {
    type Error = IssueEventDecodeError;
    fn decode(stored: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if !matches!(
            stored.event_type,
            "issue.created" | "issue.updated" | "issue.closed" | "issue.reopened" | "issue.status_changed"
        ) {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let record: Self = serde_json::from_slice(stored.payload)?;
        if record.kind() != stored.event_type {
            return Err(Self::Error::TypeMismatch);
        }
        Ok(EventDecodeOutcome::Decoded(record))
    }
}
impl trogon_decider_runtime::EventIdentity for IssueEvent {}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    deleted: BTreeMap<String, deletion::DeletedIssue>,
    #[serde(default)]
    work: BTreeMap<String, BTreeMap<String, work::LinkedWork>>,
    #[serde(default)]
    transfers: transfers::Transfers,
    #[serde(default)]
    suggestions: suggestions::Suggestions,
    #[serde(default)]
    catalog: board_domain::issue_catalog::Catalog,
    issues: BTreeMap<String, Issue>,
    numbers: BTreeMap<u64, String>,
    receipts: BTreeMap<String, BTreeMap<String, Applied>>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Applied {
    fingerprint: [u8; 32],
    id: String,
    revision: u64,
}
impl trogon_decider::StateSnapshot for Book {
    type Payload = Self;
}

impl AsRef<Self> for Book {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl trogon_decider_runtime::SnapshotType for Book {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<trogon_decider_runtime::SnapshotTypeName, Self::Error> {
        trogon_decider_runtime::SnapshotTypeName::new("board.issue_book.v1")
    }
}

impl trogon_decider_runtime::SnapshotPayloadEncode for Book {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl trogon_decider_runtime::SnapshotPayloadDecode for Book {
    type Error = serde_json::Error;

    fn decode(payload: trogon_decider_runtime::SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        serde_json::from_slice(payload.payload)
    }
}

impl Evolve<LedgerEvent> for Book {
    type Error = IssueError;
    fn evolve(mut self, record: &LedgerEvent) -> Result<Self, Self::Error> {
        let event = match record {
            LedgerEvent::Deleted(tombstone) => {
                self.issues.remove(&tombstone.id);
                self.suggestions.remove(&tombstone.id);
                for links in self.work.values_mut() {
                    links.remove(&tombstone.id);
                }
                self.deleted.insert(tombstone.id.clone(), tombstone.clone());
                return Ok(self);
            }
            LedgerEvent::Suggestion(event) => {
                self.suggestions.apply(event);
                return Ok(self);
            }
            LedgerEvent::Transfer(event) => {
                event.apply(&mut self);
                return Ok(self);
            }
            LedgerEvent::Issue(event) => event,
            LedgerEvent::Catalog(event) => {
                event.apply(&mut self)?;
                return Ok(self);
            }
        };
        let issue = &event.issue;
        if self.deleted.contains_key(&issue.id) {
            return Ok(self);
        }
        if let Some(work) = &event.work {
            self.work
                .entry(work.task_id.clone())
                .or_default()
                .insert(issue.id.clone(), *work.clone());
        }
        if !issue.is_open() {
            for link in self.work.values_mut().filter_map(|links| links.get_mut(&issue.id)) {
                if link.state == work::WorkState::Active {
                    link.state = work::WorkState::Superseded;
                    link.issue_revision = issue.revision;
                }
            }
        }
        self.suggestions.on_issue(self.issues.get(&issue.id), event);
        self.numbers.insert(issue.number, issue.id.clone());
        self.issues.insert(issue.id.clone(), issue.clone());
        if let Some(r) = &event.receipt {
            self.receipts.entry(event.actor.clone()).or_default().insert(
                r.key.clone(),
                Applied {
                    id: issue.id.clone(),
                    revision: issue.revision,
                    fingerprint: r.fingerprint,
                },
            );
        }
        Ok(self)
    }
}
impl Book {
    fn get(&self, id: &str) -> Result<&Issue, IssueError> {
        let id = if let Ok(n) = id.strip_prefix('#').unwrap_or(id).parse::<u64>() {
            self.numbers.get(&n).ok_or(IssueError::Missing)?
        } else {
            id
        };
        self.issues.get(id).ok_or(IssueError::Missing)
    }
    fn visible(&self, mut issue: Issue, board: &Board, access: &AccessContext) -> Issue {
        if let IssueStatus::Duplicate { canonical } = &mut issue.data.status
            && !self
                .issues
                .get(canonical)
                .is_some_and(|target| can_read(board, access, &target.data.channel))
        {
            canonical.clear();
        }
        issue
    }
}

fn can_read(board: &Board, access: &AccessContext, channel: &ChannelPath) -> bool {
    board.resolve(access, channel).permissions.contains(&Permission::Read)
}
fn can_edit(board: &Board, who: &Caller, issue: &Issue) -> bool {
    let rights = board.resolve(&who.access, &issue.data.channel).permissions;
    rights.contains(&Permission::Read)
        && (rights.contains(&Permission::Manage) || (rights.contains(&Permission::Post) && who.actor() == issue.author))
}

fn authorize_issue_update(
    board: &Board,
    caller: &Caller,
    issue: &Issue,
    changes: &[IssueChange],
) -> Result<(), MutationError> {
    let rights = board.resolve(&caller.access, &issue.data.channel).permissions;
    if !rights.contains(&Permission::Read) {
        return Err(IssueError::Missing.into());
    }
    if changes.iter().any(|change| matches!(change, IssueChange::Pinned(_)))
        && !board
            .resolve_board(&caller.access)
            .permissions
            .contains(&Permission::Manage)
    {
        return Err(AccessError::Denied.into());
    }
    let label_only = !changes.is_empty()
        && changes.iter().all(|change| matches!(change, IssueChange::Labels(_)))
        && rights.contains(&Permission::Label);
    if !label_only && !can_edit(board, caller, issue) {
        return Err(AccessError::Denied.into());
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum MutationError {
    #[error("{0}")]
    Domain(#[from] IssueError),
    #[error("{0}")]
    Access(#[from] AccessError),
    #[error("issue request was already applied")]
    Applied { id: String, revision: u64 },
}

#[derive(Debug, Clone, Serialize)]
enum Request {
    Create(NewIssue),
    Clone {
        source: cloning::CloneSource,
        data: NewIssue,
        assignments: cloning::CloneAssignments,
    },
    CreateForm {
        data: NewIssue,
        digest: [u8; 32],
        uploads: Vec<board_domain::issue_form::Upload>,
        origin: String,
    },
    CreateAssigned {
        data: NewIssue,
        has_workload: bool,
    },
    Update {
        id: String,
        expected: Option<u64>,
        changes: Vec<IssueChange>,
    },
}
impl Request {
    fn fingerprint(&self) -> Result<[u8; 32]> {
        let public = match self {
            Self::CreateForm { digest, .. } => return Ok(*digest),
            Self::CreateAssigned { data, .. } => Self::Create(data.clone()),
            Self::Update { id, expected, changes } => Self::Update {
                id: id.clone(),
                expected: *expected,
                changes: changes
                    .iter()
                    .map(|change| match change {
                        IssueChange::VerifiedAssignees { ids, .. } => IssueChange::Assignees(ids.clone()),
                        other => other.clone(),
                    })
                    .collect(),
            },
            other => other.clone(),
        };
        Ok(Sha256::digest(serde_json::to_vec(&public)?).into())
    }
}
struct Mutation {
    validated_canonical: Option<String>,
    request: Request,
    caller: Caller,
    board: Board,
    create_id: String,
    now: u64,
    receipt: Option<Receipt>,
}
impl Decider for Mutation {
    type StreamId = str;
    type State = Book;
    type Event = LedgerEvent;
    type DecideError = MutationError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        STREAM
    }
    fn decide(book: &Book, cmd: &Self) -> Result<Decision<Self>, MutationError> {
        Ok(Decision::event(LedgerEvent::Issue(Self::issue_event(book, cmd)?)))
    }
}

impl Mutation {
    fn issue_event(book: &Book, cmd: &Self) -> Result<Box<IssueEvent>, MutationError> {
        let actor = cmd.caller.actor();
        match &cmd.request {
            Request::Create(data)
            | Request::Clone { data, .. }
            | Request::CreateForm { data, .. }
            | Request::CreateAssigned { data, .. } => {
                let rights = cmd.board.resolve(&cmd.caller.access, &data.channel).permissions;
                if !rights.contains(&Permission::Post) || !rights.contains(&Permission::Read) {
                    return Err(AccessError::Denied.into());
                }
            }
            Request::Update { id, changes, .. } => {
                let issue = book.get(id)?;
                authorize_issue_update(&cmd.board, &cmd.caller, issue, changes)?;
            }
        }
        if let Some(receipt) = &cmd.receipt
            && let Some(prior) = book.receipts.get(&actor).and_then(|r| r.get(&receipt.key))
        {
            if prior.fingerprint != receipt.fingerprint {
                return Err(IssueError::KeyConflict.into());
            }
            return Err(MutationError::Applied {
                id: prior.id.clone(),
                revision: prior.revision,
            });
        }
        let (mut issue, kind) = match &cmd.request {
            Request::Create(data)
            | Request::Clone { data, .. }
            | Request::CreateForm { data, .. }
            | Request::CreateAssigned { data, .. } => {
                let mut data = data.clone();
                if let Request::Clone { assignments, .. } = &cmd.request {
                    assignments.apply(&cmd.board, &mut data)?;
                } else if let Request::CreateAssigned { has_workload, .. } = &cmd.request {
                    data.status.on_assignment(*has_workload);
                }
                if book.issues.contains_key(&cmd.create_id) {
                    return Err(IssueError::Invalid("issue identifier collision").into());
                }
                data.validate()?;
                book.catalog.validate_issue(&data, None)?;
                if data.status.state_reason().is_some() {
                    return Err(IssueError::Invalid("initial issue status").into());
                }
                let number = book.next_number()?;
                let (attachments, attachment_origin) = match &cmd.request {
                    Request::CreateForm { uploads, origin, .. } if !uploads.is_empty() => {
                        let attachments = uploads
                            .iter()
                            .enumerate()
                            .map(|(index, file)| board_domain::issue::Attachment {
                                number: (index + 1) as u32,
                                name: file.name.clone(),
                                size: file.content.len() as u32,
                            })
                            .collect();
                        (attachments, Some(origin.clone()))
                    }
                    _ => (Vec::new(), None),
                };
                let issue = Issue {
                    silent_mentions: if matches!(&cmd.request, Request::Clone { .. }) {
                        let mut mentioned = board_domain::thread::mentioned_handles(&data.body);
                        mentioned.extend(board_domain::thread::mentioned_handles(&data.title));
                        mentioned
                    } else {
                        BTreeSet::new()
                    },
                    attachments,
                    attachment_origin,
                    id: cmd.create_id.clone(),
                    number,
                    revision: 1,
                    pinned: false,
                    reopened_at_ms: None,
                    author: actor.clone(),
                    created_at_ms: cmd.now,
                    updated_at_ms: cmd.now,
                    data,
                };
                (issue, Kind::Created)
            }
            Request::Update { id, expected, changes } => {
                let prior = book.get(id)?;
                if expected.is_some_and(|r| r != prior.revision) {
                    return Err(IssueError::RevisionConflict.into());
                }
                let next = prior.apply(changes, cmd.now)?;
                if next.pinned && !prior.pinned && book.issues.values().filter(|i| i.pinned).take(3).count() >= 3 {
                    return Err(IssueError::Invalid("board already has three pinned issues").into());
                }
                book.catalog.validate_issue(&next.data, Some(&prior.data))?;
                let kind = match (prior.is_open(), next.is_open()) {
                    (true, false) => Kind::Closed,
                    (false, true) => Kind::Reopened,
                    _ if std::mem::discriminant(&next.data.status) != std::mem::discriminant(&prior.data.status) => {
                        Kind::StatusChanged
                    }
                    _ => Kind::Updated,
                };
                (next, kind)
            }
        };
        if matches!(&cmd.request,Request::Update{changes,..} if changes.iter().any(|c|matches!(c,IssueChange::Status(_))))
            && let IssueStatus::Duplicate { canonical } = &mut issue.data.status
        {
            canonical.clone_from(
                cmd.validated_canonical
                    .as_ref()
                    .ok_or(IssueError::Invalid("unresolved duplicate target"))?,
            );
        }
        let canonical = |issue: &Issue| match &issue.data.status {
            IssueStatus::Duplicate { canonical } => Some(canonical.clone()),
            _ => None,
        };
        let previous = book.issues.get(&issue.id).and_then(canonical);
        let current = canonical(&issue);
        let duplicate_change = (previous != current).then_some(DuplicateChange { previous, current });
        let event = IssueEvent {
            status_change: board_domain::issue_status::StatusChange::capture(book.issues.get(&issue.id), &issue),
            work: None,
            uploads: match &cmd.request {
                Request::CreateForm { uploads, .. } => uploads.clone(),
                _ => Vec::new(),
            },
            approval: None,
            duplicate_change,
            issue,
            kind,
            actor,
            receipt: cmd.receipt.clone(),
        };
        // Leave room for JetStream's headers below its default 1 MiB payload ceiling.
        if !event.uploads.is_empty()
            && event.encode().map_err(|_| IssueError::Invalid("upload event"))?.len() > 960 * 1024
        {
            return Err(IssueError::Invalid("encoded issue and attachments exceed 960 KiB").into());
        }
        Ok(Box::new(event))
    }
}

// Only check the journal for the small subset of client-supplied IDs that could
// be issue conversations. This prevents a concurrent post stealing the ID
// after the issue is committed and before its root has been materialized.
fn new_issue_id() -> String {
    let mut id = format!("thr-{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
    id.replace_range(14..17, "brd");
    id
}

impl Store {
    pub(crate) async fn has_issue_reservation(&self, board: &str, id: &str) -> Result<bool> {
        let book = self.issue_book(board).await?;
        Ok(book.issues.contains_key(id)
            || book.deleted.contains_key(id)
            || transfers::binding(&self.stream, board, id).await?.is_some())
    }

    pub(crate) async fn is_issue_conversation(&self, board: &str, id: &str) -> Result<bool> {
        if id.get(14..17) != Some("brd") {
            return Ok(false);
        }
        let book = self.issue_book(board).await?;
        Ok(book.issues.contains_key(id) || book.deleted.contains_key(id))
    }
    async fn issue_book(&self, board: &str) -> Result<Book> {
        self.state::<Book, LedgerEvent>(board, Family::Issues, STREAM).await
    }
    pub(crate) async fn visible_issue_endpoints(
        &self,
        board: &str,
        access: &AccessContext,
        ids: &[&str],
    ) -> Result<Option<Vec<Issue>>> {
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        Ok(ids
            .iter()
            .map(|id| {
                let issue = book.issues.get(*id)?;
                can_read(&grants, access, &issue.data.channel).then(|| book.visible(issue.clone(), &grants, access))
            })
            .collect())
    }

    pub(crate) async fn readable_issue_id(&self, board: &str, caller: &Caller, id: &str) -> Result<String> {
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let issue = book.get(id)?;
        ensure!(
            can_read(&grants, &caller.access, &issue.data.channel),
            IssueError::Missing
        );
        Ok(issue.id.clone())
    }

    pub(crate) async fn visible_relationship_issues(
        &self,
        board: &str,
        caller: &Caller,
        ids: &[&str],
    ) -> Result<Vec<Issue>> {
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        Ok(ids
            .iter()
            .filter_map(|id| book.issues.get(*id))
            .filter(|issue| can_read(&grants, &caller.access, &issue.data.channel))
            .cloned()
            .collect())
    }

    pub(crate) async fn editable_issue(&self, board: &str, caller: &Caller, id: &str) -> Result<Issue> {
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let issue = book.get(id)?;
        ensure!(
            can_read(&grants, &caller.access, &issue.data.channel),
            IssueError::Missing
        );
        ensure!(can_edit(&grants, caller, issue), AccessError::Denied);
        Ok(book.visible(issue.clone(), &grants, &caller.access))
    }
    pub async fn get_issue(&self, board: &str, caller: &Caller, id: &str) -> Result<Issue> {
        Box::pin(self.get_scoped_issue(board, &OneBoard { board, caller }, id)).await
    }

    pub async fn get_scoped_issue(&self, board: &str, callers: &impl BoardCallers, id: &str) -> Result<Issue> {
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let issue = book.get(id)?;
        ensure!(
            can_read(&grants, &caller.access, &issue.data.channel),
            IssueError::Missing
        );
        Box::pin(self.ensure_issue_conversation(board, issue)).await?;
        self.present_duplicate(board, callers, issue.clone()).await
    }
    pub async fn get_issue_attachment(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        number: u32,
    ) -> Result<board_domain::issue_form::Upload> {
        let issue = Box::pin(self.get_issue(board, caller, id)).await?;
        let index = issue
            .attachments
            .iter()
            .position(|a| a.number == number)
            .ok_or(IssueError::Missing)?;
        let origin = issue.attachment_origin.as_deref().ok_or(IssueError::Missing)?;
        let adapter = self.aggregate(origin, Family::Issues)?;
        let mut from = ReadFrom::Beginning;
        loop {
            let page = adapter
                .read_stream_bounded(
                    ReadStreamRequest {
                        stream_id: STREAM,
                        from,
                    },
                    crate::snapshot::PAGE.get(),
                )
                .await?;
            let Some(last) = page.events.last().map(|r| r.stream_position) else {
                return Err(IssueError::Missing.into());
            };
            for record in page.events {
                if let Some(event) = record.decode::<IssueEvent>()?.into_decoded()
                    && event.issue.id == issue.id
                    && matches!(event.kind, Kind::Created)
                {
                    return event
                        .uploads
                        .into_iter()
                        .nth(index)
                        .ok_or_else(|| IssueError::Missing.into());
                }
            }
            from = ReadFrom::after(last)?;
        }
    }
    pub async fn list_issues(&self, board: &str, caller: &Caller) -> Result<Vec<Issue>> {
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let catalog = self.tenant_definitions().await?;
        Ok(book
            .numbers
            .values()
            .filter_map(|id| book.issues.get(id))
            .filter(|issue| can_read(&grants, &caller.access, &issue.data.channel))
            .map(|issue| {
                let mut visible = book.visible(issue.clone(), &grants, &caller.access);
                catalog.present(&mut visible.data.tenant, visible.data.issue_type.is_some());
                visible
            })
            .collect())
    }
    pub async fn create_issue(&self, board: &str, caller: &Caller, data: NewIssue, key: Option<&str>) -> Result<Issue> {
        ensure!(
            !key.is_some_and(|k| k.starts_with("board.form.")),
            IssueError::Invalid("reserved issue idempotency key")
        );
        self.mutate_issue(board, caller, Request::Create(data), key).await
    }
    pub async fn create_assigned_issue(
        &self,
        board: &str,
        caller: &Caller,
        data: NewIssue,
        has_workload: bool,
        key: Option<&str>,
    ) -> Result<Issue> {
        ensure!(
            !key.is_some_and(|k| k.starts_with("board.form.")),
            IssueError::Invalid("reserved issue idempotency key")
        );
        self.mutate_issue(board, caller, Request::CreateAssigned { data, has_workload }, key)
            .await
    }

    pub async fn update_issue(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        expected: Option<u64>,
        changes: Vec<IssueChange>,
        key: Option<&str>,
    ) -> Result<Issue> {
        Box::pin(self.update_scoped_issue(board, &OneBoard { board, caller }, id, expected, changes, key)).await
    }

    pub async fn update_scoped_issue(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        id: &str,
        expected: Option<u64>,
        changes: Vec<IssueChange>,
        key: Option<&str>,
    ) -> Result<Issue> {
        Box::pin(self.apply_scoped_issue_update(board, callers, id, expected, changes, key)).await
    }

    async fn apply_scoped_issue_update(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        id: &str,
        expected: Option<u64>,
        changes: Vec<IssueChange>,
        key: Option<&str>,
    ) -> Result<Issue> {
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        ensure!(
            !key.is_some_and(|k| k.starts_with("board.form.")),
            IssueError::Invalid("reserved issue idempotency key")
        );
        let current = self.get_issue(board, &caller, id).await?;
        if self.thread_state(board, &current.id).await?.conversation.locked
            && !self
                .channel_access(board, &caller.access, &current.data.channel)
                .await?
                .permissions
                .contains(&Permission::Manage)
        {
            return Err(AccessError::Denied.into());
        }
        self.mutate_issue_scoped(
            board,
            &caller,
            callers,
            Request::Update {
                id: current.id,
                expected,
                changes,
            },
            key,
        )
        .await
    }
    async fn mutate_issue(&self, board: &str, caller: &Caller, request: Request, key: Option<&str>) -> Result<Issue> {
        self.mutate_issue_scoped(board, caller, &OneBoard { board, caller }, request, key)
            .await
    }

    async fn mutate_issue_scoped(
        &self,
        board: &str,
        caller: &Caller,
        callers: &impl BoardCallers,
        request: Request,
        key: Option<&str>,
    ) -> Result<Issue> {
        ensure!(
            key.is_none_or(|k| !k.trim().is_empty() && k.len() <= 512),
            IssueError::Invalid("idempotency key")
        );
        let receipt = key
            .map(|key| -> Result<Receipt> {
                Ok(Receipt {
                    key: key.into(),
                    fingerprint: request.fingerprint()?,
                })
            })
            .transpose()?;
        let cmd = Mutation {
            validated_canonical: None,
            request,
            caller: caller.clone(),
            board: self.board_state(board).await?,
            create_id: new_issue_id(),
            now: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?,
            receipt,
        };
        let adapter = self.aggregate(board, Family::Issues)?;
        let guarded = matches!(&cmd.request, Request::Update {changes, ..} if changes.iter().any(|change| matches!(change, IssueChange::Status(_))));
        let result: anyhow::Result<Issue> = if guarded {
            Box::pin(self.guarded_status(board, callers, cmd)).await
        } else if matches!(cmd.request, Request::Clone { .. }) || cmd.request.writes_tenant_values() {
            Box::pin(self.guarded_shared_issue(board, callers, cmd)).await
        } else {
            self.snapshot(board)
                .command(&adapter, &cmd)
                .with_headers(Headers::from_entries([("actor", caller.actor())])?)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute()
                .await
                .map_err(anyhow::Error::from)
                .map(|written| match written.events.first() {
                    LedgerEvent::Issue(e) => e.issue.clone(),
                    _ => unreachable!("issue command emitted catalog event"),
                })
        };
        let issue = match result {
            Ok(issue) => issue,
            Err(error) => {
                let Some(MutationError::Applied { id, revision }) =
                    error.chain().find_map(|e| e.downcast_ref::<MutationError>())
                else {
                    return Err(error);
                };
                self.readable_issue_id(board, caller, id).await?;
                let mut from = ReadFrom::Beginning;
                'pages: loop {
                    let page = adapter
                        .read_stream_bounded(
                            ReadStreamRequest {
                                stream_id: STREAM,
                                from,
                            },
                            crate::snapshot::PAGE.get(),
                        )
                        .await?;
                    let end = page.events.last().context("missing issue receipt")?.stream_position;
                    for record in page.events {
                        if let Some(event) = record.decode::<IssueEvent>()?.into_decoded()
                            && event.issue.id == *id
                            && event.issue.revision == *revision
                        {
                            break 'pages event.issue;
                        }
                    }
                    from = ReadFrom::after(end)?;
                }
            }
        };
        Box::pin(self.ensure_issue_conversation(board, &issue)).await?;
        let grants = self.board_state(board).await?;
        ensure!(
            can_read(&grants, &caller.access, &issue.data.channel),
            IssueError::Missing
        );
        self.present_duplicate(board, callers, issue).await
    }
    async fn ensure_issue_conversation(&self, board: &str, issue: &Issue) -> Result<()> {
        let home_number = transfers::binding(&self.stream, board, &issue.id)
            .await?
            .map_or(issue.number, |t| t.home_number);
        let cmd = ThreadCommand {
            actor_profile: None,
            actor_is_workload: false,
            can_write_locked: false,
            thread_id: issue.id.clone(),
            actor: issue.author.clone(),
            idempotency_key: Some(format!("board.issue.{}", issue.id)),
            action: ThreadAction::Post {
                channel: issue.data.channel.as_str().into(),
                content: Content {
                    markdown: format!("Conversation for issue #{home_number}"),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        };
        let current = self.thread_state(board, &issue.id).await?;
        match current.decide(&cmd) {
            Err(ThreadError::AlreadyApplied { .. }) => {}
            Ok(_) => {
                if let Err(error) = self.thread(board, &cmd).await
                    && !matches!(
                        self.thread_state(board, &issue.id).await?.decide(&cmd),
                        Err(ThreadError::AlreadyApplied { .. })
                    )
                {
                    return Err(error);
                }
            }
            Err(error) => return Err(error.into()),
        }
        if !self.board_state(board).await?.channels().contains(&issue.data.channel) {
            self.record_channel(board, issue.data.channel.clone(), &issue.author)
                .await?;
        }
        Ok(())
    }
}

pub(super) async fn last<T: serde::de::DeserializeOwned>(
    stream: &async_nats::jetstream::stream::Stream,
    subject: String,
) -> Result<Option<T>> {
    match stream.get_last_raw_message_by_subject(&subject).await {
        Ok(msg) => Ok(Some(serde_json::from_slice(&msg.payload)?)),
        Err(e) if e.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("only open issues can be cloned")]
pub struct ClosedSourceError;
pub use ClosedSourceError as ClosedSource;

pub(super) fn require_triage(board: &Board, who: &Caller, channel: &ChannelPath, create: bool) -> Result<()> {
    let rights = board.resolve(&who.access, channel).permissions;
    ensure!(
        rights.contains(&Permission::Read)
            && (rights.contains(&Permission::Label) || rights.contains(&Permission::Manage))
            && (!create || rights.contains(&Permission::Post)),
        AccessError::Denied
    );
    Ok(())
}

impl Store {
    pub(super) async fn authorized_clone_source(
        &self,
        board: &str,
        id: &str,
        callers: &impl BoardCallers,
        destination: &Caller,
    ) -> Result<Issue> {
        let who = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        ensure!(
            who.access.principal == destination.access.principal && who.actor() == destination.actor(),
            AccessError::Denied
        );
        let issue = self.issue_book(board).await?.get(id)?.clone();
        let board = self.board_state(board).await?;
        ensure!(can_read(&board, &who.access, &issue.data.channel), IssueError::Missing);
        require_triage(&board, &who, &issue.data.channel, false)?;
        Ok(issue)
    }
}

pub(super) fn metadata(
    issue: &mut Issue,
    source: &board_domain::issue_catalog::Catalog,
    target: &board_domain::issue_catalog::Catalog,
) -> Result<()> {
    let entry = |catalog: &Catalog, kind: CatalogKind, name: &str| {
        catalog
            .entries
            .values()
            .find(|e| e.definition.kind() == kind && e.name == name)
            .map(|e| e.definition.clone())
    };
    issue
        .data
        .labels
        .retain(|name| entry(target, CatalogKind::Label, name).is_some());
    if let Some(name) = &issue.data.milestone {
        let matched = matches!((entry(source,CatalogKind::Milestone,name),entry(target,CatalogKind::Milestone,name)),
           (Some(Definition::Milestone{due_on:a,..}),Some(Definition::Milestone{due_on:b,..})) if a==b);
        if !matched {
            issue.data.milestone = None;
        }
    }
    if let Some(t) = &issue.data.issue_type
        && target.managed.contains(&CatalogKind::IssueType)
        && entry(target, CatalogKind::IssueType, t).is_none()
    {
        issue.data.issue_type = None;
    }
    if target.managed.contains(&CatalogKind::Field) {
        issue.data.fields.retain(|name, _| {
            entry(source, CatalogKind::Field, name) == entry(target, CatalogKind::Field, name)
                && entry(target, CatalogKind::Field, name).is_some()
        });
    }
    target.validate_issue(&issue.data, None)?;
    Ok(())
}

impl Store {
    pub(super) async fn readable_target(&self, board: &str, callers: &impl BoardCallers, id: &str) -> Result<String> {
        let target = IssueRef::parse(board, id)?;
        let owner = self.resolve_issue_location(target.board, callers, target.id).await?;
        Ok(IssueRef {
            board: &owner.board,
            id: &owner.id,
        }
        .relative(board))
    }
}

impl Store {
    pub(crate) async fn issue_storage_home(&self, board: &str, id: &str) -> Result<String> {
        if let Some(t) = transfers::binding(self.stream(), board, id).await? {
            ensure!(t.receipt.destination.board == board, IssueError::Missing);
            Ok(t.home)
        } else {
            Ok(board.to_owned())
        }
    }
    pub(crate) async fn logical_issue_board(&self, board: &str, id: &str) -> Result<Option<String>> {
        let route = transfers::binding(&self.stream, board, id).await?;
        let home = route.as_ref().map_or(board, |t| t.home.as_str());
        if deletion::deleted(&self.stream, home, id).await? {
            return Ok(None);
        }
        Ok(Some(
            route.map_or_else(|| board.to_owned(), |t| t.receipt.destination.board),
        ))
    }
}

impl Lookups {
    pub(crate) async fn message_homes(&self, board: &str) -> Result<std::collections::BTreeSet<String>> {
        let mut homes = std::collections::BTreeSet::from([board.to_owned()]);
        homes.extend(self.store.incoming_transfers(board).await?.into_iter().map(|t| t.home));
        for home in &homes {
            self.catch_up(home).await?;
        }
        Ok(homes)
    }

    pub(crate) async fn posted_message(
        &self,
        board: &str,
        homes: &std::collections::BTreeSet<String>,
        id: &str,
    ) -> Result<Option<(u64, ThreadEvent)>> {
        for home in homes {
            let Some(value) = self.buckets.messages.get(format!("{home}.{}", component(id))).await? else {
                continue;
            };
            let seq = sequence(&value)?;
            let event = self.thread_event(home, seq).await?;
            if self.store.logical_issue_board(home, &event.thread_id).await?.as_deref() == Some(board) {
                ensure!(
                    event.message.id == id && posted(&event),
                    "message index points to the wrong event"
                );
                return Ok(Some((seq, event)));
            }
        }
        Ok(None)
    }
}
