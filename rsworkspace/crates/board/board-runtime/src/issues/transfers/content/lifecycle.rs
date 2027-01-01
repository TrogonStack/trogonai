use super::super::lifecycle_event::LifecycleEvent;
use super::{ContentPhase, TransferContentState};
use crate::{Family, Store};
use anyhow::Result;
use std::collections::BTreeSet;
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{CommandError, ConflictRetryLimit, DeciderRuntime, DecisionError, Native};
use trogonai_board_issues_proto::v1;

#[derive(Default)]
struct Lifecycle {
    last: Option<TransferContentState>,
    cancelled: BTreeSet<String>,
}

#[derive(Debug, thiserror::Error)]
enum LifecycleError {
    #[error("content phase already recorded")]
    Recorded,
    #[error("content phase conflicts with an active transfer")]
    Conflict,
    #[error("invalid transfer content history")]
    Invalid,
}

impl Lifecycle {
    fn after_cancel(&self, id: &str) -> Result<Option<TransferContentState>, LifecycleError> {
        let Some(mut current) = self.last.clone() else {
            return Ok(None);
        };
        if current.transfer_id == id {
            match current.phase {
                ContentPhase::Staging | ContentPhase::Prepared => current.phase = ContentPhase::Discarded,
                ContentPhase::Discarded => {}
                _ => return Err(LifecycleError::Conflict),
            }
        }
        Ok(Some(current))
    }
}

impl Evolve<LifecycleEvent> for Lifecycle {
    type Error = LifecycleError;
    fn evolve(self, event: &LifecycleEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event {
            LifecycleEvent::Changed(next) => {
                if state.cancelled.contains(&next.transfer_id) {
                    return Err(LifecycleError::Conflict);
                }
                let next = TransferContentState::from_proto(next.clone()).map_err(|_| LifecycleError::Invalid)?;
                if next.phase == ContentPhase::Discarded {
                    state.cancelled.insert(next.transfer_id.clone());
                }
                state.last = Some(next);
            }
            LifecycleEvent::Cancelled(cancelled) => {
                let next = state.after_cancel(&cancelled.transfer_id)?;
                if next.as_ref().map(TransferContentState::to_proto).as_ref() != cancelled.effective.as_option() {
                    return Err(LifecycleError::Invalid);
                }
                state.last = next;
                state.cancelled.insert(cancelled.transfer_id.clone());
            }
        }
        Ok(state)
    }
}

impl Terminal for Lifecycle {
    type Reason = std::convert::Infallible;

    fn terminal_reason(_: TerminalCheck<Self>) -> Option<Self::Reason> {
        None
    }
}

struct ChangePhase<'a> {
    issue: &'a str,
    next: &'a TransferContentState,
}

impl Decider for ChangePhase<'_> {
    type State = Lifecycle;
    type Event = LifecycleEvent;
    type StreamId = str;
    type DecideError = LifecycleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        self.issue
    }
    fn decide(state: Active<Lifecycle>, cmd: &Self) -> Result<Decision<Self>, LifecycleError> {
        let next = cmd.next;
        if state.cancelled.contains(&next.transfer_id) {
            return Err(LifecycleError::Conflict);
        }
        if state.last.as_ref() == Some(next) {
            return Err(LifecycleError::Recorded);
        }
        let applicable = match (&state.last, next.phase) {
            (None, ContentPhase::Staging | ContentPhase::Inactive) => true,
            (Some(old), ContentPhase::Staging)
                if old.transfer_id == next.transfer_id
                    && old.revision == next.revision
                    && old.phase == ContentPhase::Prepared =>
            {
                return Err(LifecycleError::Recorded);
            }
            (Some(old), ContentPhase::Prepared) => {
                old.transfer_id == next.transfer_id
                    && old.revision == next.revision
                    && old.phase == ContentPhase::Staging
            }
            (Some(old), ContentPhase::Staging) => {
                (old.revision < next.revision || old.revision == next.revision && old.transfer_id != next.transfer_id)
                    && matches!(
                        old.phase,
                        ContentPhase::Active | ContentPhase::Discarded | ContentPhase::Inactive
                    )
            }
            (Some(old), ContentPhase::Inactive) if old.revision > next.revision => {
                return Err(LifecycleError::Recorded);
            }
            (Some(old), ContentPhase::Inactive) => {
                old.revision < next.revision || old.revision == next.revision && old.transfer_id == next.transfer_id
            }
            (Some(old), ContentPhase::Activating | ContentPhase::Discarded) => {
                old.revision == next.revision
                    && old.transfer_id == next.transfer_id
                    && old.phase == ContentPhase::Prepared
            }
            (Some(old), ContentPhase::Active) => {
                old.revision == next.revision
                    && old.transfer_id == next.transfer_id
                    && old.phase == ContentPhase::Activating
            }
            _ => false,
        };
        if !applicable {
            return Err(LifecycleError::Conflict);
        }
        Ok(Decision::event(LifecycleEvent::Changed(next.to_proto())))
    }
}

pub(super) async fn change_phase(store: &Store, board: &str, issue: &str, next: &TransferContentState) -> Result<()> {
    let adapter = store.aggregate(board, Family::TransferContent)?;
    #[cfg(test)]
    let adapter = super::state_write_test_hook::Observed::new(adapter, issue, next.phase == ContentPhase::Staging);
    let command = ChangePhase { issue, next };
    match DeciderRuntime::new(&adapter, Native)
        .with_conflict_retry(ConflictRetryLimit::try_new(32)?)
        .execute(&command)
        .await
    {
        Ok(_) | Err(CommandError::Decision(DecisionError::Rejected(LifecycleError::Recorded))) => Ok(()),
        Err(CommandError::Decision(DecisionError::Rejected(LifecycleError::Conflict))) => {
            Err(super::ContentError::Stale.into())
        }
        Err(error) => Err(error.into()),
    }
}

struct Cancel<'a> {
    issue: &'a str,
    transfer: &'a str,
}
impl Decider for Cancel<'_> {
    type State = Lifecycle;
    type Event = LifecycleEvent;
    type StreamId = str;
    type DecideError = LifecycleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        self.issue
    }
    fn decide(state: Active<Lifecycle>, cmd: &Self) -> Result<Decision<Self>, LifecycleError> {
        if state.cancelled.contains(cmd.transfer) {
            return Err(LifecycleError::Recorded);
        }
        let effective = state
            .after_cancel(cmd.transfer)?
            .as_ref()
            .map(TransferContentState::to_proto)
            .into();
        Ok(Decision::event(LifecycleEvent::Cancelled(
            v1::TransferContentCancelled {
                transfer_id: cmd.transfer.into(),
                effective,
            },
        )))
    }
}

pub(super) async fn cancel(store: &Store, board: &str, issue: &str, transfer: &str) -> Result<()> {
    let adapter = store.aggregate(board, Family::TransferContent)?;
    let cmd = Cancel { issue, transfer };
    match DeciderRuntime::new(&adapter, Native)
        .with_conflict_retry(ConflictRetryLimit::try_new(32)?)
        .execute(&cmd)
        .await
    {
        Ok(_) | Err(CommandError::Decision(DecisionError::Rejected(LifecycleError::Recorded))) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
