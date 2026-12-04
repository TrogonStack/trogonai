//! The persisted shapes inside an [`Authority`](super::Authority).

use std::num::NonZeroU64;

use crate::handoff::{
    ClaimRequest, HandoffError, RecoveryLimit, RecoveryTarget, Settlement, WorkerAdmissionId, WorkerAdmissionMetadata,
    WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim, WorkerId,
};
use crate::journal::{JournalCursor, JournalEpoch, JournalId, JournalSequence};
use crate::scope_status::ScopeGeneration;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use trogonai_harness_types::{ContentHash, UnixMillis};

/// A claim request as stored, without the journal it is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredRequest {
    pub(crate) worker: String,
    pub(crate) predecessor: Option<JournalEpoch>,
    pub(crate) deadline: i64,
    pub(crate) recovery_limit: usize,
}

impl From<&ClaimRequest> for StoredRequest {
    fn from(request: &ClaimRequest) -> Self {
        Self {
            worker: request.worker.as_str().to_owned(),
            predecessor: request.predecessor,
            deadline: request.deadline.as_millis(),
            recovery_limit: request.recovery_limit.get(),
        }
    }
}

impl StoredRequest {
    pub(crate) fn request(&self, id: &JournalId) -> Result<ClaimRequest, HandoffError> {
        Ok(ClaimRequest {
            journal_id: id.clone(),
            worker: WorkerId::new(self.worker.clone())?,
            predecessor: self.predecessor,
            deadline: UnixMillis::new(self.deadline),
            recovery_limit: RecoveryLimit::new(self.recovery_limit)?,
        })
    }
}

/// One worker invocation's claim and what became of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimReceipt {
    pub(crate) scope_generation: ScopeGeneration,
    pub(crate) request: StoredRequest,
    pub(crate) epoch: JournalEpoch,
    pub(crate) execution: bool,
    pub(crate) started: bool,
    pub(crate) outcome: Option<Outcome>,
    pub(crate) target: Option<Target>,
}

impl ClaimReceipt {
    /// Whether a successor must recover what this claim left.
    pub(crate) fn unresolved(&self) -> bool {
        !matches!(self.outcome, Some(Outcome::Completed | Outcome::Failed))
    }

    /// The repair target a successor inherits with what this claim left.
    pub(crate) fn inherited_target(&self) -> Option<&Target> {
        self.target.as_ref().filter(|_| self.unresolved())
    }

    pub(crate) fn claim(&self, id: &JournalId) -> Result<WorkerClaim, HandoffError> {
        let request = self.request.request(id)?;
        Ok(if self.execution {
            WorkerClaim::confirmed(request, self.epoch)
        } else {
            WorkerClaim::confirmed_terminal(request, self.epoch)
        })
    }
}

/// The journal work a terminal repair is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    turn: NonZeroU64,
    input: Option<JournalId>,
}

impl From<RecoveryTarget> for Target {
    fn from(target: RecoveryTarget) -> Self {
        Self {
            turn: target.turn_id,
            input: target.input,
        }
    }
}

impl From<&Target> for RecoveryTarget {
    fn from(target: &Target) -> Self {
        Self {
            turn_id: target.turn,
            input: target.input.clone(),
        }
    }
}

/// A settled invocation's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Completed,
    Failed,
    Cutoff,
    EngineStopped,
}

impl From<Settlement> for Outcome {
    fn from(value: Settlement) -> Self {
        match value {
            Settlement::Completed => Self::Completed,
            Settlement::Failed => Self::Failed,
            Settlement::Cutoff => Self::Cutoff,
            Settlement::EngineStopped => Self::EngineStopped,
        }
    }
}

impl From<Outcome> for Settlement {
    fn from(value: Outcome) -> Self {
        match value {
            Outcome::Completed => Self::Completed,
            Outcome::Failed => Self::Failed,
            Outcome::Cutoff => Self::Cutoff,
            Outcome::EngineStopped => Self::EngineStopped,
        }
    }
}

/// A retained worker admission, prepared and possibly admitted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredAdmission {
    pub(crate) id: String,
    source: StoredRequest,
    source_epoch: JournalEpoch,
    expected_epoch: JournalEpoch,
    expected_sequence: JournalSequence,
    prefix_fingerprint: ContentHash,
    pub(crate) destination: StoredRequest,
    #[serde(serialize_with = "encode", deserialize_with = "decode")]
    metadata: Vec<u8>,
    pub(crate) admitted: Option<JournalEpoch>,
}

impl StoredAdmission {
    pub(crate) fn prepared(request: &WorkerAdmissionRequest, source: StoredRequest) -> Self {
        Self {
            id: request.id.as_str().to_owned(),
            source,
            source_epoch: request.source.epoch(),
            expected_epoch: request.expected.epoch,
            expected_sequence: request.expected.sequence,
            prefix_fingerprint: request.prefix_fingerprint,
            destination: StoredRequest::from(&request.destination),
            metadata: request.metadata.as_bytes().to_vec(),
            admitted: None,
        }
    }

    pub(crate) fn receipt(&self, journal: &JournalId) -> Result<WorkerAdmissionReceipt, HandoffError> {
        Ok(WorkerAdmissionReceipt::confirmed(WorkerAdmissionRequest {
            id: WorkerAdmissionId::new(self.id.clone())?,
            source: WorkerClaim::confirmed(self.source.request(journal)?, self.source_epoch),
            expected: JournalCursor {
                epoch: self.expected_epoch,
                sequence: self.expected_sequence,
            },
            prefix_fingerprint: self.prefix_fingerprint,
            destination: self.destination.request(journal)?,
            metadata: WorkerAdmissionMetadata::new(self.metadata.clone())?,
        }))
    }

    pub(crate) fn status(&self, journal: &JournalId) -> Result<WorkerAdmissionStatus, HandoffError> {
        let receipt = self.receipt(journal)?;
        Ok(match self.admitted {
            Some(epoch) => WorkerAdmissionStatus::Admitted {
                claim: WorkerClaim::confirmed(receipt.request().destination.clone(), epoch),
                admission: receipt,
            },
            None => WorkerAdmissionStatus::Prepared(receipt),
        })
    }
}

/// Host metadata is opaque bytes; base64 keeps the record near their size.
fn encode<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&STANDARD.encode(bytes))
}

fn decode<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    let text = String::deserialize(deserializer)?;
    STANDARD.decode(text).map_err(serde::de::Error::custom)
}
