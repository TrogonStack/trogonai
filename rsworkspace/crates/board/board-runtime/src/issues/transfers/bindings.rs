use super::driver::Effects;
use std::convert::Infallible;
use trogonai_board_issues_proto::v1::TransferStep;

use anyhow::Result;
use buffa::Message;
use trogon_decider::{
    Active, Decider, Decision, EventData, EventDecode, EventEncode, EventType, Evolve, Terminal, TerminalCheck,
    WritePrecondition,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, DecisionError, EventIdentity, Headers,
};
use trogonai_board_issues_proto::v1;

use crate::{Family, Store};

#[derive(Clone, Debug, PartialEq)]
struct IssueHomeBindingOutcome {
    location: v1::IssueLocation,
}

#[derive(Clone, Debug, PartialEq)]
enum Binding {
    Home(IssueHomeBindingOutcome),
    Owner(Box<v1::Transfer>),
}

#[derive(Debug, thiserror::Error)]
pub enum BindingError {
    #[error("issue binding already recorded")]
    AlreadyBound,
    #[error("older issue owner revision")]
    Stale,
    #[error("conflicting issue binding")]
    Conflict,
    #[error("invalid issue binding payload")]
    Invalid,
}

impl EventIdentity for Binding {}

impl EventType for Binding {
    type Error = Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Home(_) => "issue.home",
            Self::Owner(_) => "issue.owner",
        })
    }
}

impl EventEncode for Binding {
    type Error = Infallible;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(match self {
            Self::Home(home) => home.location.encode_to_vec(),
            Self::Owner(owner) => owner.encode_to_vec(),
        })
    }
}

pub(super) fn validate_home(home: &v1::IssueLocation) -> Result<(), BindingError> {
    if !board_domain::board::valid_board_id(&home.board)
        || !board_domain::board::valid_issue_id(&home.id)
        || home.number == 0
    {
        return Err(BindingError::Invalid);
    }
    Ok(())
}

impl EventDecode for Binding {
    type Error = BindingError;
    fn decode(data: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let event = match data.event_type {
            "issue.home" => Self::Home(IssueHomeBindingOutcome {
                location: v1::IssueLocation::decode_from_slice(data.payload).map_err(|_| BindingError::Invalid)?,
            }),
            "issue.owner" => Self::Owner(Box::new(
                <v1::Transfer as buffa::Message>::decode_from_slice(data.payload).map_err(|_| BindingError::Invalid)?,
            )),
            _ => return Err(BindingError::Invalid),
        };
        match &event {
            Binding::Home(home) => validate_home(&home.location)?,
            Binding::Owner(owner) => {
                crate::issues::proto::transfer_from_proto(owner).map_err(|_| BindingError::Invalid)?;
            }
        }
        Ok(Some(event))
    }
}

#[derive(Default)]
struct Bound(Option<Binding>);

impl Bound {
    fn compare(&self, next: &Binding) -> Result<(), BindingError> {
        match (&self.0, next) {
            (None, _) => Ok(()),
            (Some(Binding::Owner(prior)), Binding::Owner(new)) if prior.receipt.revision < new.receipt.revision => {
                Ok(())
            }
            (Some(Binding::Owner(prior)), Binding::Owner(new)) if prior.receipt.revision > new.receipt.revision => {
                Err(BindingError::Stale)
            }
            (Some(prior), proposed) if prior == proposed => Err(BindingError::AlreadyBound),
            _ => Err(BindingError::Conflict),
        }
    }
}

impl Evolve<Binding> for Bound {
    type Error = BindingError;
    fn evolve(mut self, event: &Binding) -> Result<Self, BindingError> {
        match self.compare(event) {
            Ok(()) => self.0 = Some(event.clone()),
            Err(BindingError::AlreadyBound | BindingError::Stale) => {}
            Err(error) => return Err(error),
        }
        Ok(self)
    }
}

impl Terminal for Bound {
    type Outcome = IssueHomeBindingOutcome;

    fn terminal_outcome(state: TerminalCheck<Self>) -> Option<Self::Outcome> {
        match state.0.as_ref()? {
            Binding::Home(home) => Some(home.clone()),
            Binding::Owner(_) => None,
        }
    }
}

struct Bind<'a> {
    issue: &'a str,
    binding: Binding,
}

impl Decider for Bind<'_> {
    type StreamId = str;
    type Event = Binding;
    type State = Bound;
    type DecideError = BindingError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        self.issue
    }
    fn decide(state: Active<Bound>, cmd: &Self) -> Result<Decision<Self>, BindingError> {
        state.compare(&cmd.binding)?;
        Ok(Decision::event(cmd.binding.clone()))
    }
}

impl Store {
    async fn bind_issue_record(&self, board: &str, actor: &str, issue: &str, binding: Binding) -> Result<()> {
        let family = match binding {
            Binding::Home(_) => Family::IssueHome,
            Binding::Owner(_) => Family::IssueOwner,
        };
        let adapter = self.aggregate(board, family)?;
        let command = Bind { issue, binding };
        match CommandExecution::new(&adapter, &command)
            .with_headers(Headers::from_entries([("actor", actor)])?)
            .with_conflict_retry(ConflictRetryLimit::try_new(16)?)
            .execute()
            .await
        {
            Ok(_)
            | Err(CommandError::Decision(DecisionError::Rejected(BindingError::AlreadyBound | BindingError::Stale))) => {
                Ok(())
            }
            Err(CommandError::Decision(DecisionError::Terminal(home))) => {
                if command.binding == Binding::Home(home) {
                    Ok(())
                } else {
                    Err(BindingError::Conflict.into())
                }
            }
            Err(CommandError::Decision(DecisionError::Rejected(error))) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn record_transfer_ownership(
        &self,
        source: &Store,
        target: &Store,
        transfer: &super::Transfer,
        effects: &Effects,
    ) -> Result<()> {
        let owner = Box::new(crate::issues::proto::transfer_to_proto(transfer));
        let id = &transfer.receipt.source.id;
        let home = IssueHomeBindingOutcome {
            location: v1::IssueLocation {
                board: transfer.home.clone(),
                id: id.clone(),
                number: transfer.home_number,
            },
        };
        let owner_subject = format!("trogonai.board.v1.events.{}.issue_owner.{id}", transfer.home);
        let canonical = self.for_board(&transfer.home).await?;
        canonical
            .bind_issue_record(&transfer.home, &transfer.actor, id, Binding::Owner(owner.clone()))
            .await?;
        effects
            .confirm(source, TransferStep::OwnerRecorded, &transfer.home, &owner_subject)
            .await?;
        let replicas = [
            (source, &transfer.receipt.source.board),
            (target, &transfer.receipt.destination.board),
        ];
        for (store, board) in replicas {
            if board != &transfer.home {
                store
                    .bind_issue_record(&transfer.home, &transfer.actor, id, Binding::Owner(owner.clone()))
                    .await?;
                effects
                    .confirm(source, TransferStep::OwnerRecorded, board, &owner_subject)
                    .await?;
            }
        }
        for (store, board) in replicas {
            store
                .bind_issue_record(board, &transfer.actor, id, Binding::Home(home.clone()))
                .await?;
            effects
                .confirm(
                    source,
                    TransferStep::HomeRecorded,
                    board,
                    &format!("trogonai.board.v1.events.{board}.issue_home.{id}"),
                )
                .await?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
