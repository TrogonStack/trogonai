use super::*;
mod projection;

pub(crate) use projection::DeletionProjection;

pub use super::DeletedIssue;
pub(crate) use super::DeletedThread;

pub(crate) fn is_issue_fence(kind: &str) -> bool {
    matches!(kind, "issue.transfer_fence" | "issue.deletion_fence")
}

enum DeletionDecision<'a> {
    Apply(DeletedIssue),
    Replay(&'a DeletedIssue),
}

fn require_deletion_access(board: &Board, caller: &Caller, channel: &ChannelPath) -> Result<(), IssueError> {
    let rights = board.resolve(&caller.access, channel).permissions;
    if rights.contains(&Permission::Read) && rights.contains(&Permission::Manage) {
        Ok(())
    } else {
        Err(IssueError::Missing)
    }
}

impl Book {
    fn deletion(&self, id: &str) -> Option<&DeletedIssue> {
        let id = if let Ok(n) = id.trim_start_matches('#').parse::<u64>() {
            self.numbers.get(&n)?
        } else {
            id
        };
        self.deleted.get(id)
    }

    fn decide_deletion(
        &self,
        board: &Board,
        caller: &Caller,
        id: &str,
        expected: u64,
        now: u64,
    ) -> Result<DeletionDecision<'_>, IssueError> {
        if let Some(prior) = self.deletion(id) {
            require_deletion_access(board, caller, &prior.channel)?;
            if expected.checked_add(1) != Some(prior.revision) || prior.principal != caller.access.principal {
                return Err(IssueError::RevisionConflict);
            }
            return Ok(DeletionDecision::Replay(prior));
        }
        let issue = self.get(id)?;
        require_deletion_access(board, caller, &issue.data.channel)?;
        if expected != issue.revision {
            return Err(IssueError::RevisionConflict);
        }
        Ok(DeletionDecision::Apply(DeletedIssue {
            id: issue.id.clone(),
            number: issue.number,
            channel: issue.data.channel.clone(),
            actor: caller.actor(),
            principal: caller.access.principal.clone(),
            revision: expected.checked_add(1).ok_or(IssueError::RevisionConflict)?,
            deleted_at_ms: now,
        }))
    }
}

impl Store {
    pub async fn deleted_issue(&self, board: &str, caller: &Caller, id: &str) -> Result<DeletedIssue> {
        let book = self.issue_book(board).await?;
        let tombstone = book.deletion(id).ok_or(IssueError::Missing)?;
        require_deletion_access(&self.board_state(board).await?, caller, &tombstone.channel)?;
        Ok(tombstone.clone())
    }

    pub async fn delete_issue(&self, board: &str, caller: &Caller, id: &str, expected: u64) -> Result<DeletedIssue> {
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
            let book = self.issue_book(board).await?;
            let grants = self.board_state(board).await?;
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?;
            let record = match book.decide_deletion(&grants, caller, id, expected, now)? {
                DeletionDecision::Apply(record) => record,
                DeletionDecision::Replay(prior) => {
                    Box::pin(self.deletions.project(board, prior)).await?;
                    return Ok(prior.clone());
                }
            };
            self.issue_storage_home(board, &record.id).await?;
            if self
                .append_board_event_at(
                    head,
                    format!("trogonai.board.v1.events.{board}.issue.issues"),
                    "issue.deleted",
                    &record.actor,
                    EventEncode::encode(&record.ledger_event())?,
                )
                .await?
            {
                Box::pin(self.deletions.project(board, &record)).await?;
                return Ok(record);
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
