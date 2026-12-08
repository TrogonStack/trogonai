use anyhow::{Result, ensure};
use board_domain::reservation::ClaimAction;
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogon_decider_runtime::{CommandError, ConflictRetryLimit};
pub(super) use trogonai_proto::issues::state_v1::issue_root_attempt_entry::Phase;
use trogonai_proto::issues::{LedgerEvent, v1};
pub(super) mod constants;
pub(crate) mod history;
use super::{Book, STREAM};
use crate::{
    Family, Store,
    reservation::{Reserved, message_identity, thread_identity},
};

#[cfg(all(test, feature = "test-support"))]
tokio::task_local! { pub(crate) static TEST_ROOT: String; pub(super) static TEST_STOP_AFTER_ROOT: (); pub(super) static TEST_STOP_AFTER_CREATE: (); }

#[derive(Clone, Copy)]
enum Action {
    Start,
    Cancel,
    Expire(u64),
    Finish,
}

struct Record<'a> {
    attempt: &'a v1::IssueRootAttempt,
    action: Action,
}

#[derive(Debug, thiserror::Error)]
pub enum RootError {
    #[error("issue conversation root belongs to another writer")]
    Taken,
    #[error("issue admission decision already recorded")]
    Recorded,
    #[error("issue admission decision conflicts with the existing attempt")]
    Conflict,
    #[error("issue admission deadline has not elapsed")]
    Live,
}

impl Decider for Record<'_> {
    type StreamId = str;
    type State = Book;
    type Event = LedgerEvent;
    type DecideError = RootError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        STREAM
    }
    fn decide(book: &Book, cmd: &Self) -> Result<Decision<Self>, RootError> {
        let attempt = cmd.attempt;
        let entry = book.root_attempts.get(&attempt.attempt_id);
        if entry.is_some_and(|prior| prior.attempt.as_option() != Some(attempt)) {
            return Err(RootError::Conflict);
        }
        let phase = entry
            .map(|prior| prior.phase.as_known().ok_or(RootError::Conflict))
            .transpose()?;
        let value = match (cmd.action, phase) {
            (Action::Start, None) => v1::IssueRootAttemptStarted {
                attempt: attempt.clone().into(),
            }
            .into(),
            (Action::Start, Some(Phase::Started)) => return Err(RootError::Recorded),
            (Action::Expire(now), Some(Phase::Started)) if now < attempt.deadline_ms => return Err(RootError::Live),
            (Action::Cancel | Action::Expire(_), Some(Phase::Started)) => v1::IssueRootAttemptCancelled {
                attempt: attempt.clone().into(),
            }
            .into(),
            (Action::Finish, Some(Phase::Created | Phase::Cancelled)) => v1::IssueRootAttemptFinished {
                attempt: attempt.clone().into(),
            }
            .into(),
            (Action::Cancel | Action::Expire(_), Some(Phase::Cancelled | Phase::Created | Phase::Finished))
            | (Action::Finish, Some(Phase::Finished)) => return Err(RootError::Recorded),
            _ => return Err(RootError::Conflict),
        };
        Ok(Decision::event(LedgerEvent { event: Some(value) }))
    }
}

impl Store {
    async fn record_root_attempt(&self, board: &str, attempt: &v1::IssueRootAttempt, action: Action) -> Result<()> {
        let adapter = self.aggregate(board, Family::Issues)?;
        let command = Record { attempt, action };
        match self
            .snapshot(board)
            .command(&adapter, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await
        {
            Ok(_) | Err(CommandError::Decide(RootError::Recorded)) => Ok(()),
            Err(CommandError::Decide(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    async fn claim_issue_root(&self, board: &str, attempt: &v1::IssueRootAttempt, action: ClaimAction) -> Result<()> {
        let root = &attempt.root;
        if action == ClaimAction::Acquire {
            self.backfill_batch_root(board, root).await?;
        }
        let holder = format!("{board}/issue/{root}/{}", attempt.attempt_id);
        for (key, owner) in [
            (thread_identity(root)?, format!("{board}/{root}")),
            (message_identity(root)?, root.clone()),
        ] {
            ensure!(
                self.transfer_claim(board, &key, &owner, &holder, action, None).await? == Reserved::Held,
                RootError::Taken
            );
        }
        Ok(())
    }

    pub(super) async fn start_issue_root(&self, board: &str, attempt: &v1::IssueRootAttempt) -> Result<()> {
        self.record_root_attempt(board, attempt, Action::Start).await?;
        if let Err(error) = self.claim_issue_root(board, attempt, ClaimAction::Acquire).await {
            if matches!(error.downcast_ref::<RootError>(), Some(RootError::Taken)) {
                self.record_root_attempt(board, attempt, Action::Cancel).await?;
                self.recover_issue_root(board, attempt).await?;
            }
            return Err(error);
        }
        Ok(())
    }

    pub(super) async fn cancel_issue_root(&self, board: &str, attempt: &v1::IssueRootAttempt) -> Result<()> {
        self.record_root_attempt(board, attempt, Action::Cancel).await
    }

    pub(crate) async fn recover_issue_roots(&self, board: &str) -> Result<()> {
        let book = self.issue_book(board).await?;
        for entry in book
            .root_attempts
            .values()
            .filter(|entry| entry.phase != Phase::Finished)
        {
            self.recover_issue_root(board, &entry.attempt).await?;
        }
        Ok(())
    }

    pub(super) async fn recover_issue_root(&self, board: &str, attempt: &v1::IssueRootAttempt) -> Result<()> {
        self.recover_issue_root_at(board, attempt, crate::clock::clock_ms()?)
            .await
    }

    pub(super) async fn recover_issue_root_at(
        &self,
        board: &str,
        attempt: &v1::IssueRootAttempt,
        now: u64,
    ) -> Result<()> {
        let mut book = self.issue_book(board).await?;
        if book
            .root_attempts
            .get(&attempt.attempt_id)
            .is_some_and(|stored| stored.phase == Phase::Started)
        {
            if now < attempt.deadline_ms {
                return Ok(());
            }
            self.record_root_attempt(board, attempt, Action::Expire(now)).await?;
            book = self.issue_book(board).await?;
        }
        let phase = book
            .root_attempts
            .get(&attempt.attempt_id)
            .ok_or(RootError::Conflict)?
            .phase
            .as_known()
            .ok_or(RootError::Conflict)?;
        match phase {
            Phase::Created => {
                if let Some(issue) = book.issues.get(&attempt.root) {
                    self.materialize_issue_conversation(board, issue, true).await?;
                }
                self.claim_issue_root(board, attempt, ClaimAction::Finalize).await?;
            }
            Phase::Cancelled => self.claim_issue_root(board, attempt, ClaimAction::Release).await?,
            Phase::Finished => return Ok(()),
            _ => return Err(RootError::Conflict.into()),
        }
        self.record_root_attempt(board, attempt, Action::Finish).await
    }
}

impl Book {
    pub(super) fn apply_root_phase(
        &mut self,
        attempt: &v1::IssueRootAttempt,
        allowed: &[Phase],
        phase: Phase,
    ) -> Result<(), board_domain::issue::IssueError> {
        let entry = self
            .root_attempts
            .get_mut(&attempt.attempt_id)
            .ok_or(board_domain::issue::IssueError::Invalid("unknown root admission"))?;
        if entry.attempt.as_option() != Some(attempt)
            || !entry.phase.as_known().is_some_and(|current| allowed.contains(&current))
        {
            return Err(board_domain::issue::IssueError::Invalid(
                "issue root admission transition",
            ));
        }
        entry.phase = phase.into();
        Ok(())
    }
}
