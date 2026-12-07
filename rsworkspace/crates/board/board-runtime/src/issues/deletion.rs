use super::*;
use crate::batch::Append;
use board_domain::board::Principal;
use buffa::Message;
use trogonai_proto::issues::v1;

pub(crate) fn is_issue_fence(kind: &str) -> bool {
    matches!(kind, "issue.transfer_fence" | "issue.deletion_fence")
}

#[derive(Clone, Debug)]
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

pub(crate) async fn deleted(stream: &async_nats::jetstream::stream::Stream, home: &str, id: &str) -> Result<bool> {
    Ok(
        last_proto::<v1::DeletedIssue>(stream, format!("trogonai.board.v1.events.{home}.issue_deleted.{id}"))
            .await?
            .is_some(),
    )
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
}

impl Store {
    async fn deletion_access(&self, board: &str, caller: &Caller, channel: &ChannelPath) -> Result<()> {
        let rights = self
            .board_state(board)
            .await?
            .resolve(&caller.access, channel)
            .permissions;
        ensure!(
            rights.contains(&Permission::Read) && rights.contains(&Permission::Manage),
            IssueError::Missing
        );
        Ok(())
    }

    pub async fn deleted_issue(&self, board: &str, caller: &Caller, id: &str) -> Result<DeletedIssue> {
        let book = self.issue_book(board).await?;
        let tombstone = book.deletion(id).ok_or(IssueError::Missing)?;
        self.deletion_access(board, caller, &tombstone.channel).await?;
        Ok(tombstone.clone())
    }

    pub async fn delete_issue(&self, board: &str, caller: &Caller, id: &str, expected: u64) -> Result<DeletedIssue> {
        for _ in 0..10 {
            let head = self.stream.get_info().await?.state.last_sequence;
            let book = self.issue_book(board).await?;
            if let Some(prior) = book.deletion(id) {
                self.deletion_access(board, caller, &prior.channel).await?;
                ensure!(
                    expected.checked_add(1) == Some(prior.revision) && prior.principal == caller.access.principal,
                    IssueError::RevisionConflict
                );
                return Ok(prior.clone());
            }
            let issue = book.get(id)?;
            self.deletion_access(board, caller, &issue.data.channel).await?;
            ensure!(expected == issue.revision, IssueError::RevisionConflict);
            let home = self.issue_storage_home(board, &issue.id).await?;
            let record = DeletedIssue {
                id: issue.id.clone(),
                number: issue.number,
                channel: issue.data.channel.clone(),
                actor: caller.actor(),
                principal: caller.access.principal.clone(),
                revision: expected.checked_add(1).ok_or(IssueError::RevisionConflict)?,
                deleted_at_ms: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?,
            };
            let batch = [
                Append::encoded(
                    format!("trogonai.board.v1.events.{board}.issue.issues"),
                    "issue.deleted",
                    EventEncode::encode(&record.ledger_event())?,
                ),
                Append::encoded(
                    format!("trogonai.board.v1.events.{home}.issue_deleted.{}", issue.id),
                    "issue.deleted",
                    record.encode_proto(),
                ),
                Append::encoded(
                    format!("trogonai.board.v1.events.{home}.thread.{}", issue.id),
                    "issue.deletion_fence",
                    DeletedThread {
                        board: board.into(),
                        channel: issue.data.channel.clone(),
                    }
                    .encode_proto(),
                ),
                Append::encoded(
                    format!("trogonai.board.v1.events.{home}.artifacts.artifacts-{}", issue.id),
                    "issue.deletion_fence",
                    v1::IssueLocation {
                        board: home.clone(),
                        id: issue.id.clone(),
                        number: issue.number,
                    }
                    .encode_to_vec(),
                ),
            ];
            if self.append_batch_at(head, &record.actor, &batch).await? {
                return Ok(record);
            }
        }
        Err(IssueError::RevisionConflict.into())
    }
}
