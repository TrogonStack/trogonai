use std::collections::BTreeSet;

use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};
use trogonai_proto::issues::v1::{
    __buffa::oneof::{transfer_decision::Decision as Outcome, transfer_process_event::Event},
    TransferDecision, TransferEffectConfirmed, TransferLock, TransferProcessDecision, TransferProcessEvent,
    TransferStep,
};

use crate::issue_book::TransferId;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProcessError {
    #[error("transfer process already recorded the same input")]
    AlreadyRecorded,
    #[error("transfer process input conflicts with its recorded evidence")]
    Conflict,
    #[error("transfer process is missing a predecessor")]
    OutOfOrder,
}

#[derive(Clone, Default, Debug)]
pub struct TransferProcess {
    lock: Option<TransferLock>,
    plan: Option<TransferProcessDecision>,
    confirmed: usize,
    admission: Option<TransferEffectConfirmed>,
    fence: Option<TransferEffectConfirmed>,
    completed: bool,
}

pub struct RecordTransferProgress {
    pub id: TransferId,
    pub event: TransferProcessEvent,
}

fn decision_identity(decision: &TransferDecision) -> Option<(&str, bool)> {
    match decision.decision.as_ref()? {
        Outcome::Accepted(arrival) => Some((&arrival.transfer.receipt.transfer_id, true)),
        Outcome::Rejected(rejection) => Some((&rejection.transfer_id, false)),
    }
}

fn validate_plan(plan: &TransferProcessDecision, lock: &TransferLock) -> Result<(), ProcessError> {
    let (id, accepted) = decision_identity(&plan.decision).ok_or(ProcessError::Conflict)?;
    if id != lock.transfer_id {
        return Err(ProcessError::Conflict);
    }
    let required = if accepted {
        &[
            TransferStep::ContentActivated,
            TransferStep::OwnerRecorded,
            TransferStep::HomeRecorded,
            TransferStep::RelationshipsRelocated,
            TransferStep::SourceDeparted,
            TransferStep::SourceRetired,
        ][..]
    } else {
        &[
            TransferStep::SourceRejected,
            TransferStep::SourceUnlocked,
            TransferStep::ContentDiscarded,
        ][..]
    };
    let mut keys = BTreeSet::new();
    let mut steps = Vec::new();
    for effect in &plan.required_effects {
        if effect.input_digest.len() != 32
            || effect.board.is_empty()
            || effect.subject.is_empty()
            || !keys.insert((effect.step as i32, &effect.board, &effect.subject))
        {
            return Err(ProcessError::Conflict);
        }
        if steps.last() != Some(&effect.step) {
            steps.push(effect.step);
        }
    }
    if !accepted && steps.last() == Some(&TransferStep::ReservationReleased) {
        steps.pop();
    }
    if steps != required {
        return Err(ProcessError::OutOfOrder);
    }
    Ok(())
}

impl TransferProcess {
    fn validate(&self, event: &Event) -> Result<(), ProcessError> {
        match event {
            Event::Started(lock) => {
                TransferId::parse(&lock.transfer_id).map_err(|_| ProcessError::Conflict)?;
                if let Some(stored) = &self.lock {
                    return Err(if stored == lock.as_ref() {
                        ProcessError::AlreadyRecorded
                    } else {
                        ProcessError::Conflict
                    });
                }
            }
            Event::AdmissionRecorded(receipt) => {
                let lock = self.lock.as_ref().ok_or(ProcessError::OutOfOrder)?;
                let effect = receipt.effect.as_option().ok_or(ProcessError::Conflict)?;
                if effect.step != TransferStep::SourceAuthorized
                    || effect.board != lock.identity.source.board
                    || effect.input_digest.len() != 32
                    || effect.subject != format!("trogonai.board.v1.events.{}.board.{}", effect.board, effect.board)
                {
                    return Err(ProcessError::Conflict);
                }
                if let Some(prior) = &self.admission {
                    return Err(if prior == effect {
                        ProcessError::AlreadyRecorded
                    } else {
                        ProcessError::Conflict
                    });
                }
                if self.plan.is_some() {
                    return Err(ProcessError::OutOfOrder);
                }
            }
            Event::ThreadFenced(effect) => {
                let lock = self.lock.as_ref().ok_or(ProcessError::OutOfOrder)?;
                if effect.step != TransferStep::ThreadFenced
                    || effect.board != lock.identity.source.board
                    || effect.subject
                        != format!(
                            "trogonai.board.v1.events.{}.thread.{}",
                            effect.board, lock.identity.source.id
                        )
                    || effect.input_digest.len() != 32
                {
                    return Err(ProcessError::Conflict);
                }
                if let Some(prior) = &self.fence {
                    return Err(if prior == effect.as_ref() {
                        ProcessError::AlreadyRecorded
                    } else {
                        ProcessError::Conflict
                    });
                }
                if self.admission.is_none() || self.plan.is_some() {
                    return Err(ProcessError::OutOfOrder);
                }
            }
            Event::Decided(plan) => {
                validate_plan(plan, self.lock.as_ref().ok_or(ProcessError::OutOfOrder)?)?;
                if let Some(stored) = &self.plan {
                    return Err(if stored == plan.as_ref() {
                        ProcessError::AlreadyRecorded
                    } else {
                        ProcessError::Conflict
                    });
                }
            }
            Event::Confirmed(effect) => self.validate_confirmation(effect)?,
            Event::Completed(decision) => {
                let plan = self.plan.as_ref().ok_or(ProcessError::OutOfOrder)?;
                if &*plan.decision != decision.as_ref() {
                    return Err(ProcessError::Conflict);
                }
                if self.confirmed != plan.required_effects.len() {
                    return Err(ProcessError::OutOfOrder);
                }
                if self.completed {
                    return Err(ProcessError::AlreadyRecorded);
                }
            }
        }
        Ok(())
    }

    fn validate_confirmation(&self, effect: &TransferEffectConfirmed) -> Result<(), ProcessError> {
        let plan = self.plan.as_ref().ok_or(ProcessError::OutOfOrder)?;
        let position = plan
            .required_effects
            .iter()
            .position(|planned| {
                planned.step == effect.step && planned.board == effect.board && planned.subject == effect.subject
            })
            .ok_or(ProcessError::Conflict)?;
        if &plan.required_effects[position] != effect {
            return Err(ProcessError::Conflict);
        }
        match position.cmp(&self.confirmed) {
            std::cmp::Ordering::Less => Err(ProcessError::AlreadyRecorded),
            std::cmp::Ordering::Equal => Ok(()),
            std::cmp::Ordering::Greater => Err(ProcessError::OutOfOrder),
        }
    }
}

impl Decider for RecordTransferProgress {
    type StreamId = str;
    type State = TransferProcess;
    type Event = TransferProcessEvent;
    type DecideError = ProcessError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.id.as_str()
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, ProcessError> {
        let event = command.event.event.as_ref().ok_or(ProcessError::Conflict)?;
        let lock = match event {
            Event::Started(lock) => lock.as_ref(),
            _ => state.lock.as_ref().ok_or(ProcessError::OutOfOrder)?,
        };
        if lock.transfer_id != command.id.as_str() {
            return Err(ProcessError::Conflict);
        }
        state.validate(event)?;
        Ok(Decision::event(command.event.clone()))
    }
}

impl Evolve<TransferProcessEvent> for TransferProcess {
    type Error = ProcessError;

    fn evolve(mut self, event: &TransferProcessEvent) -> Result<Self, ProcessError> {
        let event = event.event.as_ref().ok_or(ProcessError::Conflict)?;
        self.validate(event)?;
        match event {
            Event::Started(lock) => self.lock = Some(*lock.clone()),
            Event::Decided(plan) => self.plan = Some(*plan.clone()),
            Event::Confirmed(_) => self.confirmed += 1,
            Event::AdmissionRecorded(receipt) => self.admission = receipt.effect.clone().into_option(),
            Event::ThreadFenced(effect) => self.fence = Some(*effect.clone()),
            Event::Completed(_) => self.completed = true,
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests;
