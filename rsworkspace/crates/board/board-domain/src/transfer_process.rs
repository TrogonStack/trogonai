use std::collections::BTreeSet;

use buffa::Message;
use sha2::{Digest, Sha256};

use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_issues_proto::v1::__buffa::oneof::transfer_decision::Decision as TransferDecisionCase;
use trogonai_board_issues_proto::v1::{
    __buffa::oneof::transfer_process_event::Event, TransferDecision, TransferEffectConfirmed, TransferLock,
    TransferProcessDecision, TransferProcessEvent, TransferRejection, TransferReservationManifest, TransferStep,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueTransferTerminalReason {
    Accepted,
    Rejected,
}

#[derive(Clone, Default, Debug)]
pub struct TransferProcess {
    lock: Option<TransferLock>,
    plan: Option<TransferProcessDecision>,
    confirmed: usize,
    relationships: Option<trogonai_board_issues_proto::v1::TransferRelationshipIntent>,
    admission: Option<TransferEffectConfirmed>,
    fence: Option<TransferEffectConfirmed>,
    manifest: Option<TransferReservationManifest>,
    reservation_rejection: Option<TransferRejection>,
    completed: bool,
    quarantined_edges: Vec<trogonai_board_proto::relationships::v1::TransferEdgeQuarantined>,
}

pub struct RecordTransferProgress<'a> {
    id: &'a TransferId,
    event: Event,
}

impl<'a> RecordTransferProgress<'a> {
    pub fn new(id: &'a TransferId, event: Event) -> Result<Self, ProcessError> {
        let transfer_id = match &event {
            Event::Started(lock) => &lock.transfer_id,
            Event::Decided(plan) => decision_identity(&plan.decision).ok_or(ProcessError::Conflict)?.0,
            Event::Completed(decision) => decision_identity(decision).ok_or(ProcessError::Conflict)?.0,
            Event::ReservationsCancelled(cancel) => {
                &cancel.decision.as_option().ok_or(ProcessError::Conflict)?.transfer_id
            }
            _ => return Ok(Self { id, event }),
        };
        if transfer_id != id.as_str() {
            return Err(ProcessError::Conflict);
        }
        Ok(Self { id, event })
    }
}

fn decision_identity(decision: &TransferDecision) -> Option<(&str, bool)> {
    match decision.decision.as_ref()? {
        TransferDecisionCase::Accepted(arrival) => Some((&arrival.transfer.receipt.transfer_id, true)),
        TransferDecisionCase::Rejected(rejection) => Some((&rejection.transfer_id, false)),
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

pub fn reservation_digest(manifest: &TransferReservationManifest) -> Vec<u8> {
    let mut input = manifest.clone();
    input.input_digest.clear();
    Sha256::digest(input.encode_to_vec()).to_vec()
}

impl TransferProcess {
    pub fn relationship_intent(&self) -> Option<&trogonai_board_issues_proto::v1::TransferRelationshipIntent> {
        self.relationships.as_ref()
    }
    pub fn lock(&self) -> Option<&TransferLock> {
        self.lock.as_ref()
    }
    pub fn plan(&self) -> Option<&TransferProcessDecision> {
        self.plan.as_ref()
    }
    pub fn confirmed_count(&self) -> usize {
        self.confirmed
    }
    pub fn is_complete(&self) -> bool {
        self.completed
    }
    pub fn quarantined_edges(&self) -> &[trogonai_board_proto::relationships::v1::TransferEdgeQuarantined] {
        &self.quarantined_edges
    }

    pub fn reservation_manifest(&self) -> Option<&TransferReservationManifest> {
        self.manifest.as_ref()
    }

    /// A retry is idempotent only when its evidence matches the completed transfer.
    pub fn verify_recorded(&self, command: &RecordTransferProgress<'_>) -> Result<(), ProcessError> {
        if self
            .lock
            .as_ref()
            .is_none_or(|lock| lock.transfer_id != command.id.as_str())
        {
            return Err(ProcessError::Conflict);
        }
        match self.validate(&command.event) {
            Err(ProcessError::AlreadyRecorded) => Ok(()),
            Err(error) => Err(error),
            Ok(()) => Err(ProcessError::OutOfOrder),
        }
    }

    fn validate(&self, event: &Event) -> Result<(), ProcessError> {
        match event {
            Event::RelationshipsPlanned(intent) => {
                if let Some(prior) = &self.relationships {
                    return Err(if prior == intent.as_ref() {
                        ProcessError::AlreadyRecorded
                    } else {
                        ProcessError::Conflict
                    });
                }
                if self.lock.is_none() || self.completed || intent.source.is_unset() {
                    return Err(ProcessError::OutOfOrder);
                }
                let mut input = (**intent).clone();
                input.input_digest.clear();
                if Sha256::digest(input.encode_to_vec()).as_slice() != intent.input_digest {
                    return Err(ProcessError::Conflict);
                }
            }
            Event::EdgeQuarantined(edge) => {
                if let Some(prior) = self.quarantined_edges.iter().find(|e| {
                    e.edge_kind == edge.edge_kind
                        && e.from_issue_id == edge.from_issue_id
                        && e.to_issue_id == edge.to_issue_id
                }) {
                    return Err(if prior == edge.as_ref() {
                        ProcessError::AlreadyRecorded
                    } else {
                        ProcessError::Conflict
                    });
                }
                let plan = self.plan.as_ref().ok_or(ProcessError::OutOfOrder)?;
                if plan
                    .required_effects
                    .get(self.confirmed)
                    .is_none_or(|effect| effect.step != TransferStep::RelationshipsRelocated)
                {
                    return Err(ProcessError::OutOfOrder);
                }
                if edge.from_issue_id.is_empty()
                    || edge.to_issue_id.is_empty()
                    || edge.edge_kind.is_empty()
                    || edge.reason
                        == trogonai_board_proto::relationships::v1::transfer_edge_quarantined::Reason::Unspecified
                {
                    return Err(ProcessError::Conflict);
                }
            }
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
                    || (effect.board != lock.identity.source.board && effect.board != lock.home)
                    || effect.subject
                        != format!(
                            "trogonai.board.v1.events.{}.thread.{}",
                            effect.board,
                            crate::board::issue_thread_id(&lock.identity.source.id).ok_or(ProcessError::Conflict)?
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
            Event::ReservationsPlanned(manifest) => {
                let lock = self.lock.as_ref().ok_or(ProcessError::OutOfOrder)?;
                if self.reservation_rejection.is_some() {
                    return Err(ProcessError::OutOfOrder);
                }
                if self.fence.is_none()
                    || manifest.destination_board != lock.identity.destination_board
                    || crate::board::thread_issue_id(&manifest.root_id).as_ref() != Some(&lock.identity.source.id)
                    || manifest.home_board != lock.home
                    || manifest.input_digest != reservation_digest(manifest)
                    || manifest.message_ids.binary_search(&manifest.root_id).is_err()
                    || manifest.message_ids.windows(2).any(|pair| pair[0] >= pair[1])
                {
                    return Err(ProcessError::Conflict);
                }
                if let Some(prior) = &self.manifest {
                    return Err(if prior == manifest.as_ref() {
                        ProcessError::AlreadyRecorded
                    } else {
                        ProcessError::Conflict
                    });
                }
            }
            Event::ReservationsCancelled(cancellation) => {
                let lock = self.lock.as_ref().ok_or(ProcessError::OutOfOrder)?;
                let rejection = cancellation.decision.as_option().ok_or(ProcessError::Conflict)?;
                if rejection.transfer_id != lock.transfer_id || rejection.identity != lock.identity {
                    return Err(ProcessError::Conflict);
                }
                if let Some(prior) = &self.reservation_rejection {
                    return Err(if prior == rejection {
                        ProcessError::AlreadyRecorded
                    } else {
                        ProcessError::Conflict
                    });
                }
                if let Some(plan) = &self.plan
                    && matches!(plan.decision.decision.as_ref(), Some(TransferDecisionCase::Accepted(_)))
                {
                    return Err(ProcessError::Conflict);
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

impl Decider for RecordTransferProgress<'_> {
    type StreamId = str;
    type State = TransferProcess;
    type Event = TransferProcessEvent;
    type DecideError = ProcessError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.id.as_str()
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, ProcessError> {
        if !matches!(command.event, Event::Started(_))
            && state.lock.as_ref().ok_or(ProcessError::OutOfOrder)?.transfer_id != command.id.as_str()
        {
            return Err(ProcessError::Conflict);
        }
        state.validate(&command.event)?;
        Ok(Decision::event(TransferProcessEvent {
            event: Some(command.event.clone()),
        }))
    }
}

impl Evolve<TransferProcessEvent> for TransferProcess {
    type Error = ProcessError;

    fn evolve(self, event: &TransferProcessEvent) -> Result<Self, ProcessError> {
        let mut state = self;
        let event = event.event.as_ref().ok_or(ProcessError::Conflict)?;
        state.validate(event)?;
        match event {
            Event::Started(lock) => state.lock = Some(*lock.clone()),
            Event::Decided(plan) => state.plan = Some(*plan.clone()),
            Event::Confirmed(_) => state.confirmed += 1,
            Event::AdmissionRecorded(receipt) => state.admission = receipt.effect.clone().into_option(),
            Event::ReservationsPlanned(manifest) => state.manifest = Some(*manifest.clone()),
            Event::ReservationsCancelled(cancellation) => {
                state.reservation_rejection = cancellation.decision.clone().into_option()
            }
            Event::ThreadFenced(effect) => state.fence = Some(*effect.clone()),
            Event::RelationshipsPlanned(intent) => state.relationships = Some((**intent).clone()),
            Event::EdgeQuarantined(edge) => state.quarantined_edges.push((**edge).clone()),
            Event::Completed(_) => state.completed = true,
        }
        Ok(state)
    }
}

impl Terminal for TransferProcess {
    type Reason = IssueTransferTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        if !state.completed {
            return None;
        }
        // A completed transfer may still admit a late reservation manifest or cancellation.
        match state.plan.as_ref()?.decision.decision.as_ref()? {
            TransferDecisionCase::Accepted(_) if state.manifest.is_some() || state.fence.is_none() => {
                Some(IssueTransferTerminalReason::Accepted)
            }
            TransferDecisionCase::Rejected(_) if state.reservation_rejection.is_some() => {
                Some(IssueTransferTerminalReason::Rejected)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
