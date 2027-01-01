use super::{Book, LedgerEvent, STREAM};
use crate::{
    Family, Store,
    access::{AccessError, Caller},
};
use anyhow::{Result, ensure};
use board_domain::{
    board::Permission,
    issue::IssueError,
    issue_catalog::{CatalogEntry, CatalogKind},
};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogon_decider_runtime::{ConflictRetryLimit, Headers};

pub use super::CatalogEvent;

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
    fn decide(book: Active<Book>, cmd: &Self) -> Result<Decision<Self>, IssueError> {
        let book = book.into_state();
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
        event.ensure_locked_issues_unchanged(book)?;
        let mut catalog = book.catalog.clone();
        event.apply_def(&mut catalog);
        for existing in book.issues.values() {
            if book.transfers.saga.lock_for_issue(&existing.id).is_some() {
                continue;
            }
            let mut next = existing.clone();
            event.migrate_issue(&mut next, current)?;
            catalog.validate_issue(&next.data, Some(&existing.data))?;
        }
        Ok(Decision::event(event.ledger_event()))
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
        let snapshots = self.snapshot(board);
        let runtime = snapshots
            .runtime(&adapter)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?);
        let out = Box::pin(
            runtime
                .execute(&cmd)
                .with_headers(Headers::from_entries([("actor", caller.actor())])?)
                .into_future(),
        )
        .await?;
        let Some(event) = super::proto::decode_catalog(out.events.first())? else {
            unreachable!("catalog command emitted issue event")
        };
        Ok(event)
    }
}
