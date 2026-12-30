use crate::lookup_index::{Lookups, component, posted, sequence};
pub(crate) mod admission;
pub use admission::RootError;
pub mod artifacts;
pub mod catalog;
pub mod cloning;
#[cfg(all(test, feature = "test-support"))]
mod commit_tests;
pub mod deletion;
mod duplicates;
pub mod forms;
mod projection;
pub(crate) mod proto;
mod shared;
mod status_history;
pub mod suggestions;
pub mod transfers;
pub mod triage;
pub mod work;
mod work_artifacts;
mod work_link_reactor;
pub mod workflow;
use crate::{
    Family, Store,
    access::{AccessError, Caller},
    issue_relationships::{BoardCallers, IssueRef, OneBoard},
    on_empty::OnEmpty,
};
use anyhow::{Context, Result, ensure};
pub use board_domain::issue_book::{
    IssueLocation, Transfer, TransferArrival, TransferCommand, TransferCompletion, TransferDecision, TransferId,
    TransferIdentity, TransferLock, TransferReceipt, TransferRejection, TransferRequestKey, TransferRetry,
    TransferSaga, TransferSagaError, TransferSagaEvent, TransferSagaParts,
};
use board_domain::issue_catalog::{Catalog, CatalogKind, Definition};
use board_domain::workflow_step::WorkflowStepId;
use board_domain::{
    board::{AccessContext, Board, ChannelPath, Permission, Principal},
    issue::{FieldValue, Issue, IssueChange, IssueError, IssueStatus, NewIssue},
    issue_catalog::CatalogEntry,
    issue_form::Upload,
    thread::{Content, ThreadAction, ThreadCommand, ThreadError, ThreadEvent},
};
pub(crate) use trogonai_proto::issues::LedgerEvent;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct DeletedThread {
    pub(crate) board: String,
    pub(crate) channel: ChannelPath,
}

#[derive(Clone, Debug)]
pub struct DeletedIssue {
    pub id: String,
    pub number: u64,
    pub revision: u64,
    pub channel: ChannelPath,
    pub actor: String,
    pub principal: Principal,
    pub deleted_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    pub id: String,
    pub revision: u64,
    pub entry: Option<CatalogEntry>,
    pub at_ms: u64,
}

impl CatalogEvent {
    fn migrate_issue(&self, issue: &mut Issue, old: Option<&CatalogEntry>) -> Result<(), IssueError> {
        if let Some(old) = old
            && board_domain::issue_catalog::migrate(&mut issue.data, old, self.entry.as_ref())?
        {
            issue.revision = issue
                .revision
                .checked_add(1)
                .ok_or(IssueError::Invalid("issue revision overflow"))?;
            issue.updated_at_ms = issue.updated_at_ms.max(self.at_ms);
        }
        Ok(())
    }

    fn apply_def(&self, catalog: &mut Catalog) {
        catalog.revisions.insert(self.id.clone(), self.revision);
        match &self.entry {
            Some(entry) => {
                catalog.managed.insert(entry.definition.kind());
                catalog.entries.insert(self.id.clone(), entry.clone());
            }
            None => {
                catalog.entries.remove(&self.id);
            }
        }
    }

    fn ensure_locked_issues_unchanged(&self, book: &Book) -> Result<(), IssueError> {
        let old = book.catalog.entries.get(&self.id);
        let mut catalog = book.catalog.clone();
        self.apply_def(&mut catalog);
        for issue in book.issues.values() {
            let Some(lock) = book.transfers.saga.lock_for_issue(&issue.id) else {
                continue;
            };
            let mut migrated = issue.clone();
            self.migrate_issue(&mut migrated, old)?;
            if migrated.data != issue.data
                || (self.actor.is_some() && book.suggestions.catalog_invalidates(&issue.id, issue, &catalog))
            {
                return Err(IssueError::TransferLocked {
                    transfer_id: lock.id.to_string(),
                });
            }
        }
        Ok(())
    }

    fn apply(&self, book: &mut Book) -> Result<(), IssueError> {
        self.ensure_locked_issues_unchanged(book)?;
        let old = book.catalog.entries.get(&self.id);
        for issue in book.issues.values_mut() {
            if book.transfers.saga.lock_for_issue(&issue.id).is_some() {
                continue;
            }
            self.migrate_issue(issue, old)?;
        }
        self.apply_def(&mut book.catalog);
        if let Some(actor) = &self.actor {
            book.suggestions
                .on_catalog(&book.catalog, &book.issues, actor, self.at_ms, &book.transfers.saga);
        }
        Ok(())
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Transfers {
    pub(crate) aliases: BTreeMap<u64, String>,
    pub(crate) moved: BTreeMap<String, Transfer>,
    pub(crate) receipts: BTreeMap<String, BTreeMap<String, Transfer>>,
    pub(crate) saga: TransferSaga,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "the lock carries the complete issue needed for durable retries"
)]
pub(crate) enum TransferEvent {
    Suggestion(Box<TransferredSuggestion>),
    Locked(TransferLock),
    Departed(Transfer),
    Arrived { transfer: Transfer, issue: Box<Issue> },
    Rejected(TransferRejection),
    Unlocked(TransferRejection),
}

impl Book {
    fn record_arrival(&mut self, issue: Issue) {
        self.numbers.insert(issue.number, issue.id.clone());
        self.transfers.moved.remove(&issue.id);
        self.issues.insert(issue.id.clone(), issue);
    }

    fn record_departure(&mut self, transfer: &Transfer) {
        let source = &transfer.receipt.source;
        self.suggestions.remove(&source.id);
        self.issues.remove(&source.id);
        self.numbers.remove(&source.number);
        self.transfers.aliases.insert(source.number, source.id.clone());
        self.transfers.moved.insert(source.id.clone(), transfer.clone());
        self.transfers
            .receipts
            .entry(transfer.actor.clone())
            .or_default()
            .insert(transfer.key.clone(), transfer.clone());
    }
}

impl TransferEvent {
    fn apply(&self, book: &mut Book) -> Result<(), IssueError> {
        match self {
            Self::Suggestion(item) => {
                item.apply(&mut book.suggestions);
                Ok(())
            }
            Self::Locked(lock) => {
                book.transfers.saga.apply(&TransferSagaEvent::Locked(lock.clone()))?;
                Ok(())
            }
            Self::Rejected(rejection) => {
                book.transfers
                    .saga
                    .apply(&TransferSagaEvent::Rejected(rejection.clone()))?;
                Ok(())
            }
            Self::Unlocked(rejection) => {
                book.transfers
                    .saga
                    .apply(&TransferSagaEvent::Unlocked(rejection.clone()))?;
                Ok(())
            }
            Self::Departed(transfer) => {
                if !book
                    .transfers
                    .saga
                    .apply(&TransferSagaEvent::Departed(transfer.clone()))?
                {
                    return Ok(());
                }
                book.record_departure(transfer);
                Ok(())
            }
            Self::Arrived { transfer, issue } => {
                let arrival = TransferArrival::new(transfer.clone(), (**issue).clone())?;
                let known = book.transfers.saga.decision(&arrival.id()).is_some();
                if !known && book.issues.contains_key(&issue.id) {
                    return Err(IssueError::Invalid("destination issue identifier collision"));
                }
                if !book.transfers.saga.apply(&TransferSagaEvent::Arrived(arrival))? {
                    return Ok(());
                }
                book.record_arrival((**issue).clone());
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    Execution,
    Review,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkState {
    Active,
    Completed,
    Accepted,
    Closed,
    Failed,
    Canceled,
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedWork {
    pub issue_id: String,
    pub task_id: String,
    pub kind: WorkKind,
    pub closes_issue: bool,
    pub assignee: Principal,
    pub assignee_actor: String,
    pub state: WorkState,
    pub requested_by: String,
    pub issue_revision: u64,
    pub completed_epoch: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
pub struct LinkRequest<'a> {
    pub issue_id: &'a str,
    pub task_id: &'a str,
    pub kind: WorkKind,
    pub closes_issue: bool,
    pub if_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    SetType(String),
    AddLabel(String),
    AddField { name: String, value: FieldValue },
    AddAssignee(String),
    CloseIssue(CloseReason),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    Completed,
    NotPlanned,
    Duplicate(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Pending,
    Approved,
    Applied,
    Dismissed,
    Replaced,
    Invalidated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Proposal {
    pub action: Action,
    pub confidence: Option<Confidence>,
    pub rationale: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Suggestion {
    pub id: String,
    pub issue_id: String,
    pub actor_id: String,
    pub proposal: Proposal,
    pub created_at_ms: u64,
    pub state: State,
    pub resolved_by: Option<String>,
    pub resolved_at_ms: Option<u64>,
    pub issue_event_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SuggestionEvent {
    pub(crate) suggestion: Suggestion,
    pub(crate) receipt: Option<Receipt>,
}

pub(crate) type ActorReceipts = BTreeMap<String, BTreeMap<String, (Receipt, Suggestion)>>;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Suggestions {
    pub(crate) by_issue: BTreeMap<String, BTreeMap<String, Suggestion>>,
    pub(crate) receipts: BTreeMap<String, ActorReceipts>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct TransferredSuggestion {
    pub(crate) item: Suggestion,
    pub(crate) retry: Option<(String, Receipt)>,
}

impl TransferredSuggestion {
    fn apply(&self, suggestions: &mut Suggestions) {
        let item = &self.item;
        if let Some((actor, receipt)) = &self.retry {
            suggestions
                .receipts
                .entry(item.issue_id.clone())
                .or_default()
                .entry(actor.clone())
                .or_default()
                .insert(receipt.key.clone(), (receipt.clone(), item.clone()));
        } else {
            suggestions
                .by_issue
                .entry(item.issue_id.clone())
                .or_default()
                .insert(item.id.clone(), item.clone());
        }
    }
}

impl Suggestions {
    fn remove(&mut self, issue: &str) {
        self.by_issue.remove(issue);
        self.receipts.remove(issue);
    }

    fn transfer(
        &self,
        from: &str,
        to: &str,
        issue: &Issue,
        catalog: &board_domain::issue_catalog::Catalog,
        actor: &str,
    ) -> Result<Vec<TransferredSuggestion>> {
        let current = self
            .by_issue
            .get(&issue.id)
            .into_iter()
            .flat_map(|m| m.values())
            .map(|item| (item, None));
        let retries = self
            .receipts
            .get(&issue.id)
            .into_iter()
            .flat_map(|m| m.iter())
            .flat_map(|(actor, receipts)| {
                receipts
                    .values()
                    .map(move |(receipt, item)| (item, Some((actor.clone(), receipt.clone()))))
            });
        current
            .chain(retries)
            .map(|(item, retry)| {
                let mut item = item.clone();
                if let Action::CloseIssue(CloseReason::Duplicate(id)) = &mut item.proposal.action {
                    *id = crate::issue_relationships::IssueRef::parse(from, id)?.relative(to);
                }
                if retry.is_none()
                    && item.state == State::Pending
                    && item.proposal.action.validate(issue, catalog).is_err()
                {
                    item.resolve(State::Invalidated, actor, issue.updated_at_ms, Some(issue.revision));
                }
                Ok(TransferredSuggestion { item, retry })
            })
            .collect()
    }

    fn apply(&mut self, event: &SuggestionEvent) {
        let item = &event.suggestion;
        let records = self.by_issue.entry(item.issue_id.clone()).or_default();
        let actor = item.resolved_by.as_ref().unwrap_or(&item.actor_id);
        if let Some(receipt) = &event.receipt {
            self.receipts
                .entry(item.issue_id.clone())
                .or_default()
                .entry(actor.clone())
                .or_default()
                .insert(receipt.key.clone(), (receipt.clone(), item.clone()));
        }
        for other in records.values_mut().filter(|other| {
            other.id != item.id
                && other.state == State::Pending
                && other.proposal.action.competes(&item.proposal.action)
        }) {
            match item.state {
                State::Pending if other.actor_id == item.actor_id => {
                    other.resolve(State::Replaced, actor, item.created_at_ms, None)
                }
                State::Approved => other.resolve(
                    State::Dismissed,
                    actor,
                    item.resolved_at_ms.unwrap_or(item.created_at_ms),
                    None,
                ),
                _ => {}
            }
        }
        records.insert(item.id.clone(), item.clone());
    }

    fn on_issue(&mut self, before: Option<&Issue>, event: &IssueEvent) {
        if let Some(approval) = &event.approval {
            self.apply(approval);
        }
        if let Some(records) = self.by_issue.get_mut(&event.issue.id) {
            for item in records.values_mut().filter(|s| s.state == State::Pending) {
                let action = &item.proposal.action;
                if action.satisfied(&event.issue) && before.is_some_and(|i| !action.satisfied(i)) {
                    item.resolve(
                        State::Applied,
                        &event.actor,
                        event.issue.updated_at_ms,
                        Some(event.issue.revision),
                    );
                } else if matches!(action, Action::CloseIssue(_)) && !event.issue.is_open() {
                    item.resolve(
                        State::Invalidated,
                        &event.actor,
                        event.issue.updated_at_ms,
                        Some(event.issue.revision),
                    );
                }
            }
        }
    }

    fn on_catalog(
        &mut self,
        catalog: &board_domain::issue_catalog::Catalog,
        issues: &BTreeMap<String, Issue>,
        actor: &str,
        at_ms: u64,
        transfers: &TransferSaga,
    ) {
        for (issue_id, records) in &mut self.by_issue {
            if transfers.lock_for_issue(issue_id).is_some() {
                continue;
            }
            if let Some(issue) = issues.get(issue_id) {
                for item in records.values_mut().filter(|s| s.state == State::Pending) {
                    if item.proposal.action.validate(issue, catalog).is_err() {
                        item.resolve(State::Invalidated, actor, at_ms, None);
                    }
                }
            }
        }
    }

    fn catalog_invalidates(
        &self,
        issue_id: &str,
        issue: &Issue,
        catalog: &board_domain::issue_catalog::Catalog,
    ) -> bool {
        self.by_issue
            .get(issue_id)
            .into_iter()
            .flat_map(|records| records.values())
            .any(|item| item.state == State::Pending && item.proposal.action.validate(issue, catalog).is_err())
    }
}

#[derive(Clone, Debug, Serialize)]
pub enum Command {
    Propose(Proposal),
    Approve(String),
    Dismiss(String),
}

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
    time::{SystemTime, UNIX_EPOCH},
};
use trogon_decider::{Active, Decider, Decision, EventDecode, WritePrecondition};
use trogon_decider_runtime::{
    AppendFailure, CommandError, ConflictRetryLimit, Headers, ReadFrom, ReadStreamRequest, StreamAppend,
    StreamPosition, StreamRead,
};

mod constants;
use constants::STREAM;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Receipt {
    key: String,
    fingerprint: [u8; 32],
}

#[derive(Debug, Clone)]
pub(crate) struct IssueEvent {
    pub(crate) status_change: Option<board_domain::issue_status::StatusChange>,
    pub(crate) work: Option<Box<work::LinkedWork>>,
    approval: Option<Box<suggestions::SuggestionEvent>>,
    pub(crate) duplicate_change: Option<DuplicateChange>,
    pub(crate) triage: Option<board_domain::triage::TriageEntry>,
    uploads: Vec<board_domain::issue_form::Upload>,
    pub issue: Issue,
    pub actor: String,
    kind: Kind,
    receipt: Option<Receipt>,
}

#[derive(Debug, Clone)]
pub(crate) struct DuplicateChange {
    pub previous: Option<String>,
    pub current: Option<String>,
}

#[derive(Debug, Clone)]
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
#[derive(Clone, Default)]
pub(crate) struct Book {
    root_attempts: BTreeMap<String, trogonai_proto::issues::state_v1::IssueRootAttemptEntry>,
    deleted: BTreeMap<String, deletion::DeletedIssue>,
    work: BTreeMap<String, BTreeMap<String, work::LinkedWork>>,
    triage: BTreeMap<String, board_domain::triage::TriageEntry>,
    transfers: transfers::Transfers,
    suggestions: suggestions::Suggestions,
    catalog: board_domain::issue_catalog::Catalog,
    issues: BTreeMap<String, Issue>,
    numbers: BTreeMap<u64, String>,
    receipts: BTreeMap<String, BTreeMap<String, Applied>>,
    workflow: board_domain::workflow::Workflow,
    state: trogonai_proto::issues::state_v1::IssueBookState,
}
#[derive(Clone)]
struct Applied {
    fingerprint: [u8; 32],
    id: String,
    revision: u64,
}
impl Book {
    fn get(&self, id: &str) -> Result<&Issue, IssueError> {
        let id = if let Ok(n) = id.strip_prefix('#').unwrap_or(id).parse::<u64>() {
            if let Some(lock) = self.transfers.saga.lock_for_number(n) {
                return Err(IssueError::TransferLocked {
                    transfer_id: lock.id.to_string(),
                });
            }
            self.numbers.get(&n).ok_or(IssueError::Missing)?
        } else {
            if !board_domain::board::valid_issue_id(id) {
                return Err(IssueError::Missing);
            }
            if let Some(lock) = self.transfers.saga.lock_for_issue(id) {
                return Err(IssueError::TransferLocked {
                    transfer_id: lock.id.to_string(),
                });
            }
            id
        };
        self.issues.get(id).ok_or(IssueError::Missing)
    }
    fn visible(&self, mut issue: Issue, board: &Board, access: &AccessContext) -> Issue {
        issue.workflow_step_id = self.workflow.effective_step_id(&issue);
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
        triage: Option<triage::Intake>,
    },
    CreateAssigned {
        data: NewIssue,
        has_workload: bool,
    },
    CreateAtStep {
        data: NewIssue,
        step_id: board_domain::workflow_step::WorkflowStepId,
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
    root_attempt: Option<trogonai_proto::issues::v1::IssueRootAttempt>,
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
    fn decide(book: Active<'_, Book>, cmd: &Self) -> Result<Decision<Self>, MutationError> {
        let book = book.into_state();
        let event = Self::issue_event(book, cmd)?;
        let mut record = event.ledger_event().map_err(IssueError::from)?;
        if let Some(attempt) = &cmd.root_attempt {
            let entry = book
                .root_attempts
                .get(&attempt.attempt_id)
                .ok_or(IssueError::AdmissionCancelled)?;
            if entry.phase != admission::Phase::Started || entry.attempt.as_option() != Some(attempt) {
                return Err(IssueError::AdmissionCancelled.into());
            }
            if let Some(trogonai_proto::issues::IssueBookEventCase::Created(created)) = record.event.as_mut() {
                created.root_attempt_id = Some(attempt.attempt_id.clone());
            } else {
                return Err(IssueError::Invalid("unexpected root admission event").into());
            }
        }
        Ok(Decision::event(record))
    }
}

/// An issue-ledger event prepared from facts gathered at a pinned ledger position.
struct Prepared {
    event: LedgerEvent,
}

impl Decider for Prepared {
    type StreamId = str;
    type State = Book;
    type Event = LedgerEvent;
    type DecideError = std::convert::Infallible;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        STREAM
    }
    fn decide(_: Active<'_, Book>, cmd: &Self) -> Result<Decision<Self>, std::convert::Infallible> {
        Ok(Decision::event(cmd.event.clone()))
    }
}

type LedgerAppendError = <crate::aggregate::Aggregate as StreamAppend<str>>::Error;
type LedgerOutcome<T, D, EV, RS, RD, ET, EE, DE> =
    Result<T, CommandError<D, EV, RS, RD, LedgerAppendError, ET, EE, DE>>;

/// Reads a guarded ledger write's outcome: `false` when the ledger moved, so the caller gathers again.
fn ledger_written<T, D, EV, RS, RD, ET, EE, DE>(
    adapter: &crate::aggregate::Aggregate,
    outcome: LedgerOutcome<T, D, EV, RS, RD, ET, EE, DE>,
) -> Result<bool>
where
    CommandError<D, EV, RS, RD, LedgerAppendError, ET, EE, DE>: std::error::Error + Send + Sync + 'static,
{
    match outcome {
        Ok(_) => Ok(true),
        Err(CommandError::Append(error))
            if StreamAppend::<str>::classify_append_failure(adapter, &error) == AppendFailure::WriteConflict =>
        {
            Ok(false)
        }
        Err(CommandError::PreconditionConflict(_)) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

impl Mutation {
    fn issue_event(book: &Book, cmd: &Self) -> Result<Box<IssueEvent>, MutationError> {
        let actor = cmd.caller.actor();
        match &cmd.request {
            Request::Create(data)
            | Request::Clone { data, .. }
            | Request::CreateForm { data, .. }
            | Request::CreateAssigned { data, .. }
            | Request::CreateAtStep { data, .. } => {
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
        let (mut issue, mut kind) = match &cmd.request {
            Request::Create(data)
            | Request::Clone { data, .. }
            | Request::CreateForm { data, .. }
            | Request::CreateAssigned { data, .. }
            | Request::CreateAtStep { data, .. } => {
                let mut data = data.clone();
                let mut workflow_step_id = None;
                if let Request::CreateAtStep { step_id, .. } = &cmd.request {
                    let step = book
                        .workflow
                        .resolve_explicit(step_id, None)
                        .map_err(|_| IssueError::Invalid("workflow step"))?;
                    if step.base_status == board_domain::workflow_step::WorkflowBaseStatus::Duplicate {
                        return Err(IssueError::Invalid("a duplicate needs a canonical issue").into());
                    }
                    data.status = step
                        .base_status
                        .to_issue_status(None)
                        .map_err(|_| IssueError::Invalid("workflow step"))?;
                    workflow_step_id = Some(step.id.clone());
                }
                if let Request::Clone { assignments, .. } = &cmd.request {
                    assignments.apply(&cmd.board, &mut data)?;
                } else if let Request::CreateAssigned { has_workload, .. } = &cmd.request {
                    data.status.on_assignment(*has_workload);
                }
                if workflow_step_id.is_none() {
                    let base = board_domain::workflow_step::WorkflowBaseStatus::from_issue_status(&data.status);
                    workflow_step_id = Some(
                        book.workflow
                            .resolve_status(base, None)
                            .map_err(|_| IssueError::Invalid("workflow step"))?,
                    );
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
                let started_at_ms = (data.status.category() == "started").then_some(cmd.now);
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
                    thread_id: board_domain::board::issue_thread_id(&cmd.create_id)
                        .ok_or(IssueError::Invalid("issue ID"))?,
                    number,
                    revision: 1,
                    pinned: false,
                    reopened_at_ms: None,
                    author: actor.clone(),
                    created_at_ms: cmd.now,
                    updated_at_ms: cmd.now,
                    data,
                    workflow_step_id,
                    started_at_ms,
                };
                (issue, Kind::Created)
            }
            Request::Update { id, expected, changes } => {
                let prior = book.get(id)?;
                if expected.is_some_and(|r| r != prior.revision) {
                    return Err(IssueError::RevisionConflict.into());
                }
                let resolved = self::workflow::resolve_transition(book, prior, changes, cmd.now)?;
                let mut next = prior.apply(&resolved.changes, cmd.now)?;
                next.workflow_step_id = resolved.step_id;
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
        let previous_issue = book.issues.get(&issue.id);
        let status_change = board_domain::issue_status::StatusChange::capture_with_steps(
            previous_issue,
            &issue,
            previous_issue.and_then(|issue| book.issue_step_descriptor(issue)),
            book.issue_step_descriptor(&issue),
        );
        if matches!(kind, Kind::Updated) && status_change.is_some() {
            kind = Kind::StatusChanged;
        }
        let triage = match &cmd.request {
            Request::CreateForm {
                triage: Some(intake), ..
            } => Some(intake.entry(&issue.id, cmd.now)),
            _ => None,
        };
        let event = IssueEvent {
            status_change,
            work: None,
            uploads: match &cmd.request {
                Request::CreateForm { uploads, .. } => uploads.clone(),
                _ => Vec::new(),
            },
            approval: None,
            duplicate_change,
            triage,
            issue,
            kind,
            actor,
            receipt: cmd.receipt.clone(),
        };
        // Leave room for JetStream's headers below its default 1 MiB payload ceiling.
        if !event.uploads.is_empty()
            && event
                .encode_ledger()
                .map_err(|_| IssueError::Invalid("upload event"))?
                .len()
                > 960 * 1024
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
    #[cfg(all(test, feature = "test-support"))]
    if let Ok(Some(id)) = admission::TEST_ROOT.try_with(|root| board_domain::board::thread_issue_id(root)) {
        return id;
    }
    let mut id = format!("iss_{}", ulid::Ulid::generate().to_string().to_ascii_lowercase());
    id.replace_range(14..17, "brd");
    id
}

pub(crate) fn issue_id(id: &str) -> Result<()> {
    ensure!(
        board_domain::board::valid_issue_id(id),
        crate::InvalidRequest("invalid issue ID")
    );
    Ok(())
}

pub(crate) fn discussion_id(id: &str) -> Result<String> {
    board_domain::board::issue_thread_id(id).ok_or_else(|| crate::InvalidRequest("invalid issue ID").into())
}

pub(crate) fn issue_for_thread(thread: &str) -> Result<String> {
    board_domain::board::thread_issue_id(thread).ok_or_else(|| crate::InvalidRequest("invalid thread ID").into())
}

impl Store {
    pub(crate) async fn has_issue_reservation(&self, board: &str, thread: &str) -> Result<bool> {
        let id = &issue_for_thread(thread)?;
        let book = self.issue_book(board).await?;
        Ok(book.issues.contains_key(id)
            || book.deleted.contains_key(id)
            || transfers::binding(&self.stream, board, id).await?.is_some())
    }

    pub(crate) async fn is_issue_conversation(&self, board: &str, thread: &str) -> Result<bool> {
        if thread.get(14..17) != Some("brd") {
            return Ok(false);
        }
        let id = &issue_for_thread(thread)?;
        let book = self.issue_book(board).await?;
        Ok(book.issues.contains_key(id) || book.deleted.contains_key(id))
    }

    pub(crate) async fn issue_exists(&self, board: &str, id: &str) -> Result<bool> {
        let book = self.issue_book(board).await?;
        Ok(book.issues.contains_key(id))
    }

    async fn issue_book(&self, board: &str) -> Result<Book> {
        Box::pin(self.state::<Book, LedgerEvent>(board, Family::Issues, STREAM)).await
    }

    async fn issue_book_at(&self, board: &str) -> Result<(Book, u64)> {
        Box::pin(self.state_at::<Book, LedgerEvent>(board, Family::Issues, STREAM)).await
    }

    /// Last sequence of any board's issue ledger, the guard for writes that extend tenant-wide duplicate links.
    async fn issue_ledgers_last(&self) -> Result<u64> {
        match self
            .stream
            .get_last_raw_message_by_subject(crate::family_guard::ISSUE_LEDGERS)
            .await
        {
            Ok(message) => Ok(message.sequence),
            Err(error) if error.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => Ok(0),
            Err(error) => Err(error.into()),
        }
    }

    /// Runs a command on the issue ledger, guarded by the ledger position its inputs were gathered at.
    ///
    /// Returns `false` when the ledger subject moved since `at`, so the caller gathers again.
    /// Writes to other subjects of the events stream never move this guard.
    /// An `at` of 0 means the inputs were gathered from an empty ledger, so the write runs under
    /// [`OnEmpty`] and conflicts with any event on the subject.
    async fn commit_at<C>(&self, board: &str, command: &C, actor: &str, at: u64) -> Result<bool>
    where
        C: Decider<StreamId = str, State = Book, Event = LedgerEvent> + Sync,
        C::DecideError: std::error::Error + Send + Sync + 'static,
    {
        let adapter = self.aggregate(board, Family::Issues)?;
        let snapshots = self.snapshot(board);
        let headers = Headers::from_entries([("actor", actor)])?;
        match NonZeroU64::new(at) {
            Some(at) => ledger_written(
                &adapter,
                snapshots
                    .command(&adapter, command)
                    .with_headers(headers)
                    .with_expected_revision(StreamPosition::new(at))
                    .execute()
                    .await,
            ),
            None => ledger_written(
                &adapter,
                snapshots
                    .command(&adapter, &OnEmpty(command))
                    .with_headers(headers)
                    .execute()
                    .await,
            ),
        }
    }

    /// Like [`Self::commit_at`], but guarded by the last sequence of every board's issue ledger.
    async fn commit_in_family<C>(&self, board: &str, command: &C, actor: &str, expected: u64) -> Result<bool>
    where
        C: Decider<StreamId = str, State = Book, Event = LedgerEvent> + Sync,
        C::DecideError: std::error::Error + Send + Sync + 'static,
    {
        let adapter = crate::family_guard::FamilyGuarded {
            ledger: self.aggregate(board, Family::Issues)?,
            js: self.js.clone(),
            board: board.to_owned(),
            expected,
        };
        let snapshots = self.snapshot(board);
        match snapshots
            .command(&adapter, command)
            .with_headers(Headers::from_entries([("actor", actor)])?)
            .execute()
            .await
        {
            Ok(_) => Ok(true),
            Err(CommandError::Append(crate::relationship_graph::FeedError::Conflict)) => Ok(false),
            Err(error) => Err(error.into()),
        }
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
        if let Some(uploads) =
            crate::issues::transfers::content::local_issue_uploads(self.stream(), board, &issue.id).await?
        {
            return uploads.into_iter().nth(index).ok_or_else(|| IssueError::Missing.into());
        }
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
                if let Some(event) = record
                    .decode::<LedgerEvent>()?
                    .into_decoded()
                    .as_ref()
                    .map(proto::decode_issue)
                    .transpose()?
                    .flatten()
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
        Box::pin(self.mutate_issue(board, caller, Request::Create(data), key)).await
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
        Box::pin(self.mutate_issue(board, caller, Request::CreateAssigned { data, has_workload }, key)).await
    }

    pub async fn create_issue_at_step(
        &self,
        board: &str,
        caller: &Caller,
        data: NewIssue,
        step_id: board_domain::workflow_step::WorkflowStepId,
        key: Option<&str>,
    ) -> Result<Issue> {
        ensure!(
            !key.is_some_and(|k| k.starts_with("board.form.")),
            IssueError::Invalid("reserved issue idempotency key")
        );
        Box::pin(self.mutate_issue(board, caller, Request::CreateAtStep { data, step_id }, key)).await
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

    fn github_automation_edit(
        caller: &Caller,
        operation: &crate::github_automation::TransitionOperation,
    ) -> Result<(Caller, String, Request)> {
        let change = match &operation.target.step_id {
            Some(id) => IssueChange::WorkflowStep(
                WorkflowStepId::parse(id).map_err(|_| IssueError::Invalid("automation workflow target"))?,
            ),
            None => IssueChange::Status(operation.target.base_status.clone()),
        };
        let mut actor = caller.clone();
        actor.profile = Some(crate::github_automation::AUTOMATION_PROFILE.into());
        let key = format!("board.github-automation.{}", operation.id);
        let request = Request::Update {
            id: operation.issue_id.clone(),
            expected: Some(operation.expected_issue_revision),
            changes: vec![change],
        };
        Ok((actor, key, request))
    }

    pub(crate) async fn github_automation_applied_revision(
        &self,
        board: &str,
        caller: &Caller,
        operation: &crate::github_automation::TransitionOperation,
    ) -> Result<Option<u64>> {
        let (actor, key, request) = Self::github_automation_edit(caller, operation)?;
        let book = self.issue_book(board).await?;
        let Some(applied) = book
            .receipts
            .get(&actor.actor())
            .and_then(|receipts| receipts.get(&key))
        else {
            return Ok(None);
        };
        ensure!(
            applied.id == operation.issue_id && applied.fingerprint == request.fingerprint()?,
            IssueError::KeyConflict
        );
        Ok(Some(applied.revision))
    }

    /// Applies one automation intent through the same guarded status path as
    /// a caller edit. The operation carries the expected issue revision, so a
    /// concurrent human change wins and the intent is settled as stale.
    pub(crate) async fn apply_github_automation_status(
        &self,
        board: &str,
        caller: &Caller,
        operation: &crate::github_automation::TransitionOperation,
    ) -> Result<Issue> {
        ensure!(
            !matches!(operation.target.base_status, IssueStatus::Duplicate { .. }),
            IssueError::Invalid("automation cannot mark a duplicate")
        );
        let (actor, key, request) = Self::github_automation_edit(caller, operation)?;
        Box::pin(self.mutate_issue(board, &actor, request, Some(&key))).await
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
        if self.thread_state(board, &current.thread_id).await?.conversation.locked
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
        Box::pin(self.mutate_issue_scoped(board, caller, &OneBoard { board, caller }, request, key)).await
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
        let mut cmd = Mutation {
            root_attempt: None,
            validated_canonical: None,
            request,
            caller: caller.clone(),
            board: self.board_state(board).await?,
            create_id: new_issue_id(),
            now: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?,
            receipt,
        };
        if !matches!(cmd.request, Request::Update { .. }) {
            let book = self.issue_book(board).await?;
            match Mutation::issue_event(&book, &cmd) {
                Ok(event) => {
                    let attempt = trogonai_proto::issues::v1::IssueRootAttempt {
                        attempt_id: ulid::Ulid::generate().to_string(),
                        root: event.issue.thread_id,
                        deadline_ms: cmd.now.saturating_add(admission::constants::ADMISSION_TIMEOUT_MS),
                    };
                    Box::pin(self.start_issue_root(board, &attempt)).await?;
                    #[cfg(all(test, feature = "test-support"))]
                    if admission::TEST_STOP_AFTER_ROOT.try_with(|_| ()).is_ok() {
                        anyhow::bail!("stopped after root reservation");
                    }
                    cmd.root_attempt = Some(attempt);
                }
                Err(MutationError::Applied { .. }) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let attempt = cmd.root_attempt.clone();
        let adapter = self.aggregate(board, Family::Issues)?;
        let guarded = matches!(&cmd.request, Request::Update {changes, ..} if changes.iter().any(|change| matches!(change, IssueChange::Status(_) | IssueChange::WorkflowStep(_))));
        let result: anyhow::Result<Issue> = if guarded {
            Box::pin(self.guarded_status(board, callers, cmd)).await
        } else if matches!(cmd.request, Request::Clone { .. }) || cmd.request.writes_tenant_values() {
            Box::pin(self.guarded_shared_issue(board, callers, cmd)).await
        } else {
            let snapshots = self.snapshot(board);
            let execution = snapshots
                .command(&adapter, &cmd)
                .with_headers(Headers::from_entries([("actor", caller.actor())])?)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?);
            Box::pin(execution.execute())
                .await
                .map_err(anyhow::Error::from)
                .and_then(|written| {
                    let event = written.events.first();
                    Ok(proto::decode_issue(event)?
                        .context("issue command emitted non-issue event")?
                        .issue)
                })
        };
        if let Some(attempt) = &attempt {
            #[cfg(all(test, feature = "test-support"))]
            if result.is_ok() && admission::TEST_STOP_AFTER_CREATE.try_with(|_| ()).is_ok() {
                anyhow::bail!("stopped after issue creation");
            }
            if result.is_err() {
                self.cancel_issue_root(board, attempt).await?;
            }
            Box::pin(self.recover_issue_root(board, attempt)).await?;
        }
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
                        if let Some(event) = record
                            .decode::<LedgerEvent>()?
                            .into_decoded()
                            .as_ref()
                            .map(proto::decode_issue)
                            .transpose()?
                            .flatten()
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
        let book = self.issue_book(board).await?;
        if let Some(entry) = book
            .root_attempts
            .values()
            .find(|entry| entry.attempt.root == issue.thread_id && entry.phase == admission::Phase::Created)
        {
            return Box::pin(self.recover_issue_root(board, &entry.attempt)).await;
        }
        Box::pin(self.materialize_issue_conversation(board, issue, false)).await
    }

    async fn materialize_issue_conversation(
        &self,
        board: &str,
        issue: &Issue,
        admission_holds_root: bool,
    ) -> Result<()> {
        let home_number = transfers::binding(&self.stream, board, &issue.id)
            .await?
            .map_or(issue.number, |t| t.home_number);
        let cmd = issue_root_command(issue, home_number);
        let current = self.thread_state(board, &issue.thread_id).await?;
        match current.decide(&cmd) {
            Err(ThreadError::AlreadyApplied { .. }) => {}
            Ok(_) => {
                let written = if admission_holds_root {
                    self.schemas.check_action(&cmd.action).await?;
                    self.execute_thread_command(
                        board,
                        &cmd,
                        None,
                        None,
                        crate::connector_write::ConnectorWriteIds::default(),
                    )
                    .await
                } else {
                    self.thread(board, &cmd).await
                };
                if let Err(error) = written
                    && !matches!(
                        self.thread_state(board, &issue.thread_id).await?.decide(&cmd),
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

pub(crate) fn issue_root_command(issue: &Issue, home_number: u64) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: issue.thread_id.clone(),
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
    }
}

pub(super) async fn last_proto<T: buffa::Message + Default>(
    stream: &async_nats::jetstream::stream::Stream,
    subject: String,
) -> Result<Option<T>> {
    match stream.get_last_raw_message_by_subject(&subject).await {
        Ok(msg) => Ok(Some(T::decode_from_slice(&msg.payload)?)),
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
        if let Some(state) = crate::issues::transfers::content::content_state(self.stream(), board, id).await? {
            match state.phase {
                crate::issues::transfers::content::ContentPhase::Active => return Ok(board.to_owned()),
                crate::issues::transfers::content::ContentPhase::Staging
                | crate::issues::transfers::content::ContentPhase::Prepared
                | crate::issues::transfers::content::ContentPhase::Activating
                | crate::issues::transfers::content::ContentPhase::Inactive => {
                    return Err(IssueError::Missing.into());
                }
                crate::issues::transfers::content::ContentPhase::Discarded => {}
            }
        }
        if let Some(t) = transfers::binding(self.stream(), board, id).await? {
            ensure!(t.receipt.destination.board == board, IssueError::Missing);
            return Ok(t.home);
        }
        Ok(board.to_owned())
    }
    pub(crate) async fn logical_issue_board(&self, board: &str, id: &str) -> Result<Option<String>> {
        let route = transfers::binding(&self.stream, board, id).await?;
        let home = route.as_ref().map_or(board, |t| t.home.as_str());
        let destination = route.as_ref().map(|t| t.receipt.destination.board.as_str());
        if Box::pin(self.deletions.deleted(home, id)).await? {
            return Ok(None);
        }
        if home != board && Box::pin(self.deletions.deleted(board, id)).await? {
            return Ok(None);
        }
        if let Some(destination) = destination
            && destination != home
            && destination != board
            && Box::pin(self.deletions.deleted(destination, id)).await?
        {
            return Ok(None);
        }
        Ok(Some(
            route.map_or_else(|| board.to_owned(), |t| t.receipt.destination.board),
        ))
    }

    /// Routing for physical thread/artifact copies. Inactive or in-flight
    /// local content is hidden even when the issue-book binding still points
    /// at this board.
    pub(crate) async fn logical_content_board(&self, board: &str, thread: &str) -> Result<Option<String>> {
        self.logical_issue_content_board(board, &issue_for_thread(thread)?)
            .await
    }

    pub(crate) async fn logical_issue_content_board(&self, board: &str, id: &str) -> Result<Option<String>> {
        let content = crate::issues::transfers::content::content_state(self.stream(), board, id).await?;
        if let Some(state) = &content
            && matches!(
                state.phase,
                crate::issues::transfers::content::ContentPhase::Staging
                    | crate::issues::transfers::content::ContentPhase::Prepared
                    | crate::issues::transfers::content::ContentPhase::Activating
                    | crate::issues::transfers::content::ContentPhase::Inactive
            )
        {
            return Ok(None);
        }
        self.logical_issue_board(board, id).await
    }
}

impl Lookups {
    pub(crate) async fn message_homes(&self, board: &str) -> Result<std::collections::BTreeSet<String>> {
        let mut homes = std::collections::BTreeSet::from([board.to_owned()]);
        for transfer in self.store.incoming_transfers(board).await? {
            let local = crate::issues::transfers::content::content_state(
                self.store.stream(),
                board,
                &transfer.receipt.destination.id,
            )
            .await?;
            if local.is_none()
                || local.is_some_and(|state| state.phase == crate::issues::transfers::content::ContentPhase::Discarded)
            {
                homes.insert(transfer.home);
            }
        }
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
            if self
                .store
                .logical_content_board(home, &event.thread_id)
                .await?
                .as_deref()
                == Some(board)
            {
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
