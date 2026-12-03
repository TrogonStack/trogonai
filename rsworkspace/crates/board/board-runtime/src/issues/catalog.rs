use super::{Book, IssueEvent, STREAM};
use crate::{
    Family, Store,
    access::{AccessError, Caller},
};
use anyhow::{Result, ensure};
use board_domain::{
    board::Permission,
    issue::{Issue, IssueError},
    issue_catalog::{CatalogEntry, CatalogKind, migrate},
};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, WritePrecondition,
};
use trogon_decider_runtime::{ConflictRetryLimit, Headers};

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
            && migrate(&mut issue.data, old, self.entry.as_ref())?
        {
            issue.revision = issue
                .revision
                .checked_add(1)
                .ok_or(IssueError::Invalid("issue revision overflow"))?;
            issue.updated_at_ms = issue.updated_at_ms.max(self.at_ms);
        }
        Ok(())
    }
    fn apply_def(&self, catalog: &mut board_domain::issue_catalog::Catalog) {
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
    pub(super) fn apply(&self, book: &mut Book) -> Result<(), IssueError> {
        let old = book.catalog.entries.get(&self.id);
        for issue in book.issues.values_mut() {
            self.migrate_issue(issue, old)?;
        }
        self.apply_def(&mut book.catalog);
        if let Some(actor) = &self.actor {
            book.suggestions
                .on_catalog(&book.catalog, &book.issues, actor, self.at_ms);
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) enum LedgerEvent {
    Deleted(super::deletion::DeletedIssue),
    Transfer(Box<super::transfers::TransferEvent>),
    Suggestion(Box<super::suggestions::SuggestionEvent>),
    Issue(Box<IssueEvent>),
    Catalog(CatalogEvent),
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
    type Error = board_domain::thread::EventDecodeError;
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
            let event: super::transfers::TransferEvent = serde_json::from_slice(stored.payload)?;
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

struct Edit {
    actor: String,
    id: String,
    entry: Option<CatalogEntry>,
    expected: u64,
    at_ms: u64,
}
impl Decider for Edit {
    type StreamId = str;
    type State = Book;
    type Event = LedgerEvent;
    type DecideError = IssueError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        STREAM
    }
    fn decide(book: &Book, cmd: &Self) -> Result<Decision<Self>, IssueError> {
        let current = book.catalog.entries.get(&cmd.id);
        let revision = book.catalog.revisions.get(&cmd.id).copied().unwrap_or_default();
        if revision != cmd.expected {
            return Err(IssueError::RevisionConflict);
        }
        if current.is_none() && cmd.entry.is_none() {
            return Err(IssueError::Missing);
        }
        let revision = revision
            .checked_add(1)
            .ok_or(IssueError::Invalid("catalog revision overflow"))?;
        let mut entry = cmd.entry.clone();
        if let Some(e) = &mut entry {
            e.validate()?;
            if e.id != cmd.id || current.is_some_and(|old| old.definition.kind() != e.definition.kind()) {
                return Err(IssueError::Invalid("catalog identity or kind change"));
            }
            if book.catalog.entries.values().any(|other| {
                other.id != e.id
                    && other.definition.kind() == e.definition.kind()
                    && other.name.eq_ignore_ascii_case(&e.name)
            }) {
                return Err(IssueError::Invalid("duplicate catalog name"));
            }
            e.revision = revision;
        }
        let event = CatalogEvent {
            actor: Some(cmd.actor.clone()),
            id: cmd.id.clone(),
            entry,
            revision,
            at_ms: cmd.at_ms,
        };
        let mut catalog = book.catalog.clone();
        event.apply_def(&mut catalog);
        for existing in book.issues.values() {
            let mut next = existing.clone();
            event.migrate_issue(&mut next, current)?;
            catalog.validate_issue(&next.data, Some(&existing.data))?;
        }
        Ok(Decision::event(LedgerEvent::Catalog(event)))
    }
}

impl Store {
    async fn authorize_catalog(&self, board: &str, caller: &Caller, permission: Permission) -> Result<()> {
        let rights = self.board_state(board).await?.resolve_board(&caller.access).permissions;
        ensure!(
            rights.contains(&Permission::Read) && rights.contains(&permission),
            AccessError::Denied
        );
        Ok(())
    }
    pub async fn milestone_labels(
        &self,
        board: &str,
        caller: &Caller,
        milestone: &str,
    ) -> Result<std::collections::BTreeSet<String>> {
        ensure!(
            !milestone.trim().is_empty(),
            IssueError::Invalid("milestone ID or name")
        );
        let grants = self.board_state(board).await?;
        let book = self.issue_book(board).await?;
        let name = book
            .catalog
            .entries
            .get(milestone)
            .filter(|entry| entry.definition.kind() == CatalogKind::Milestone)
            .map_or(milestone, |entry| entry.name.as_str());
        Ok(book
            .issues
            .values()
            .filter(|issue| {
                issue.data.milestone.as_deref() == Some(name)
                    && super::can_read(&grants, &caller.access, &issue.data.channel)
            })
            .flat_map(|issue| issue.data.labels.iter().cloned())
            .collect())
    }
    pub async fn list_issue_metadata(
        &self,
        board: &str,
        caller: &Caller,
        kind: Option<CatalogKind>,
    ) -> Result<Vec<CatalogEntry>> {
        self.authorize_catalog(board, caller, Permission::Read).await?;
        Ok(self
            .issue_book(board)
            .await?
            .catalog
            .entries
            .into_values()
            .filter(|e| kind.is_none_or(|k| e.definition.kind() == k))
            .collect())
    }
    pub async fn get_issue_metadata(&self, board: &str, caller: &Caller, id: &str) -> Result<CatalogEntry> {
        self.authorize_catalog(board, caller, Permission::Read).await?;
        Ok(self
            .issue_book(board)
            .await?
            .catalog
            .entries
            .remove(id)
            .ok_or(IssueError::Missing)?)
    }
    pub async fn change_issue_metadata(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        expected: u64,
        entry: Option<CatalogEntry>,
    ) -> Result<CatalogEvent> {
        self.authorize_catalog(board, caller, Permission::Manage).await?;
        let cmd = Edit {
            actor: caller.actor(),
            id: id.into(),
            expected,
            entry,
            at_ms: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?,
        };
        let adapter = self.aggregate(board, Family::Issues)?;
        let out = self
            .snapshot(board)
            .command(&adapter, &cmd)
            .with_headers(Headers::from_entries([("actor", caller.actor())])?)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await?;
        let LedgerEvent::Catalog(event) = out.events.first() else {
            unreachable!("catalog command emitted issue event")
        };
        Ok(event.clone())
    }
}
