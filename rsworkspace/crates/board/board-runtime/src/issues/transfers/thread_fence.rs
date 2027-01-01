use anyhow::Result;
use board_domain::{
    issue_book::TransferId,
    thread::{ThreadChange, ThreadChangeCase, ThreadError, ThreadEvent, ThreadState},
};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogon_decider_runtime::{CommandError, ConflictRetryLimit, DeciderRuntime, DecisionError, Native};
use trogonai_board_threads_proto::threads::v1::{
    TransferFenceAcquired, TransferFenceDeclined, TransferFenceReleased, transfer_fence_declined::Reason,
};

use crate::{Family, Store};

#[derive(Clone, Copy)]
pub(super) enum FenceAction {
    Acquire { manager: bool },
    Release,
}

struct Fence<'a> {
    action: FenceAction,
    thread: &'a str,
    owner: &'a TransferId,
}

fn refusal(reason: Reason) -> ThreadError {
    match reason {
        Reason::Enrolled => ThreadError::Enrolled,
        Reason::ConversationLocked => ThreadError::Locked,
        Reason::Unspecified => ThreadError::Invalid("transfer fence refusal"),
    }
}

impl Decider for Fence<'_> {
    type StreamId = str;
    type State = ThreadState;
    type Event = ThreadEvent;
    type DecideError = ThreadError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        self.thread
    }

    fn decide(state: Active<ThreadState>, cmd: &Self) -> Result<Decision<Self>, ThreadError> {
        let owner = cmd.owner.as_str();
        if let Some(prior) = state
            .declined_transfer_fences
            .iter()
            .find(|prior| prior.transfer_id == owner)
        {
            return Err(match cmd.action {
                FenceAction::Acquire { .. } => refusal(prior.reason),
                FenceAction::Release => ThreadError::NoChange,
            });
        }
        if state.closed_transfer_fences.iter().any(|closed| closed == owner) {
            return Err(match cmd.action {
                FenceAction::Acquire { .. } => ThreadError::TransferFenced,
                FenceAction::Release => ThreadError::NoChange,
            });
        }
        let change: ThreadChangeCase = match (cmd.action, state.transfer_fence.as_deref()) {
            (FenceAction::Acquire { .. }, Some(held)) if held == owner => return Err(ThreadError::NoChange),
            (FenceAction::Acquire { .. }, Some(_)) => return Err(ThreadError::TransferFenced),
            (FenceAction::Acquire { .. }, None) if state.task().is_some() => TransferFenceDeclined {
                transfer_id: owner.into(),
                reason: Reason::Enrolled,
            }
            .into(),
            (FenceAction::Acquire { manager: false }, None) if state.conversation().locked => TransferFenceDeclined {
                transfer_id: owner.into(),
                reason: Reason::ConversationLocked,
            }
            .into(),
            (FenceAction::Acquire { .. }, None) => TransferFenceAcquired {
                transfer_id: owner.into(),
            }
            .into(),
            (FenceAction::Release, _) => TransferFenceReleased {
                transfer_id: owner.into(),
            }
            .into(),
        };
        Ok(Decision::event(ThreadEvent {
            change: ThreadChange { change: Some(change) }.into(),
            ..Default::default()
        }))
    }
}

impl Store {
    pub(super) async fn transfer_thread_fence(
        &self,
        board: &str,
        issue_id: &str,
        owner: &TransferId,
        action: FenceAction,
    ) -> Result<()> {
        if matches!(action, FenceAction::Release) {
            self.transfer_artifact_fence(board, issue_id, owner.as_str(), true)
                .await?;
        }
        let aggregate = self.aggregate(board, Family::TransferThread)?;
        let thread = &crate::issues::discussion_id(issue_id)?;
        let command = Fence { action, thread, owner };
        match DeciderRuntime::new(&aggregate, Native)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute(&command)
            .await
        {
            Ok(result) => match result
                .state
                .declined_transfer_fences
                .iter()
                .find(|prior| prior.transfer_id == owner.as_str())
            {
                Some(prior) => Err(refusal(prior.reason).into()),
                None => Ok(()),
            },
            Err(CommandError::Decision(DecisionError::Rejected(ThreadError::NoChange))) => Ok(()),
            Err(CommandError::Decision(DecisionError::Rejected(error))) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }
}
