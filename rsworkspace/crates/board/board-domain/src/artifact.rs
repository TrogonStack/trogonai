use sha2::{Digest, Sha256};
use std::ops::Deref;

pub mod digest;
pub mod fence;
pub mod media;
pub mod task_outputs;

use crate::issue_form::Upload;
use media::MediaChange;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};

pub use trogonai_board_proto::artifacts::state_v1;
pub use trogonai_board_proto::artifacts::v1;
pub use v1::__buffa::oneof::artifact_outcome::Outcome as ArtifactOutcomeCase;
pub use v1::{
    Artifact, ArtifactEvent, ArtifactKind, ArtifactMedia, ArtifactOutcome, DeletedArtifact, MovedArtifact, NewArtifact,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactPatch {
    pub name: Option<String>,
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ArtifactReceipt {
    key: String,
    fingerprint: [u8; 32],
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ArtifactError {
    #[error("artifact transfer fence belongs to a different or closed transfer")]
    TransferFenceConflict,
    #[error("artifact fence transition already recorded")]
    AlreadyFenced,

    #[error("invalid artifact {0}")]
    Invalid(&'static str),
    #[error("issue artifact not found")]
    Missing,
    #[error("issue artifact revision changed")]
    RevisionConflict,
    #[error("idempotency key belongs to another artifact request")]
    KeyConflict,
    #[error("artifact request has been applied")]
    Applied { number: u64, revision: u64 },
}

pub fn validate_content(content: &NewArtifact) -> Result<(), ArtifactError> {
    if content.name.trim().is_empty() || content.name.len() > 1024 {
        return Err(ArtifactError::Invalid("name"));
    }
    if content.body.trim().is_empty() || content.body.len() > 256 * 1024 {
        return Err(ArtifactError::Invalid("body"));
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ArtifactRequest {
    WithMedia {
        request: Box<Self>,
        change: MediaChange,
    },
    Create(NewArtifact),
    Move {
        number: u64,
        before: Option<u64>,
        expected_order: String,
    },
    Update {
        number: u64,
        expected: Option<u64>,
        patch: ArtifactPatch,
    },
    Delete {
        number: u64,
        expected: Option<u64>,
    },
}

#[repr(transparent)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "state_v1::ArtifactsStateSnapshot")]
pub struct Artifacts(state_v1::ArtifactsStateSnapshot);

impl Artifacts {
    fn require_writable(&self) -> Result<(), ArtifactError> {
        if self.transfer_fence.is_some() {
            return Err(ArtifactError::TransferFenceConflict);
        }
        Ok(())
    }

    pub fn order(&self) -> Vec<u64> {
        self.0.order.as_option().map_or_else(
            || {
                let mut numbers: Vec<_> = self.0.active.iter().map(|artifact| artifact.number).collect();
                numbers.sort_unstable();
                numbers
            },
            |order| order.numbers.clone(),
        )
    }

    pub fn order_token(issue: &str, numbers: &[u64]) -> String {
        let mut digest = Sha256::new();
        digest.update(issue.as_bytes());
        for number in numbers {
            digest.update(number.to_be_bytes());
        }
        hex::encode(digest.finalize())
    }

    fn order_numbers_mut(&mut self) -> Option<&mut Vec<u64>> {
        self.0.order.as_option_mut().map(|order| &mut order.numbers)
    }

    fn set_order(&mut self, numbers: Vec<u64>) {
        self.0.order = state_v1::ArtifactOrder { numbers }.into();
    }

    fn moved_order(&self, number: u64, before: Option<u64>) -> Result<Vec<u64>, ArtifactError> {
        self.get(number)?;
        let mut order = self.order();
        if before == Some(number) {
            return Ok(order);
        }
        order.retain(|n| *n != number);
        let index = match before {
            Some(anchor) => order.iter().position(|n| *n == anchor).ok_or(ArtifactError::Missing)?,
            None => order.len(),
        };
        order.insert(index, number);
        Ok(order)
    }

    fn upsert_active(&mut self, artifact: Artifact) {
        if let Some(current) = self
            .0
            .active
            .iter_mut()
            .find(|current| current.number == artifact.number)
        {
            *current = artifact;
        } else {
            self.0.active.push(artifact);
            self.0.active.sort_by_key(|artifact| artifact.number);
        }
    }

    fn applied(&self, actor: &str, key: &str) -> Option<&state_v1::AppliedReceipt> {
        self.0
            .applied
            .iter()
            .find(|applied| applied.actor == actor)?
            .receipts
            .iter()
            .find(|receipt| receipt.key == key)
    }

    fn record_applied(&mut self, actor: String, receipt: &v1::ArtifactReceipt, number: u64, revision: u64) {
        let actor_index = match self.0.applied.iter().position(|applied| applied.actor == actor) {
            Some(index) => index,
            None => {
                self.0.applied.push(state_v1::AppliedActor {
                    actor: actor.clone(),
                    receipts: Vec::new(),
                });
                self.0.applied.sort_by(|left, right| left.actor.cmp(&right.actor));
                self.0
                    .applied
                    .iter()
                    .position(|applied| applied.actor == actor)
                    .unwrap_or_default()
            }
        };
        let applied = state_v1::AppliedReceipt {
            key: receipt.key.clone(),
            fingerprint: receipt.fingerprint.clone(),
            number,
            revision,
        };
        let receipts = &mut self.0.applied[actor_index].receipts;
        if let Some(current) = receipts.iter_mut().find(|current| current.key == receipt.key) {
            *current = applied;
        } else {
            receipts.push(applied);
            receipts.sort_by(|left, right| left.key.cmp(&right.key));
        }
    }

    pub fn get(&self, number: u64) -> Result<&Artifact, ArtifactError> {
        self.0
            .active
            .iter()
            .find(|artifact| artifact.number == number)
            .ok_or(ArtifactError::Missing)
    }

    pub fn list(mut self) -> Vec<Artifact> {
        self.0.active.sort_by_key(|artifact| artifact.number);
        self.0.active
    }
}

impl Deref for Artifacts {
    type Target = state_v1::ArtifactsStateSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TryFrom<state_v1::ArtifactsStateSnapshot> for Artifacts {
    type Error = ArtifactError;

    fn try_from(value: state_v1::ArtifactsStateSnapshot) -> Result<Self, Self::Error> {
        for artifact in &value.active {
            validate_artifact_ids(&artifact.id, &artifact.issue_id)?;
        }
        Ok(Self(value))
    }
}

impl From<Artifacts> for state_v1::ArtifactsStateSnapshot {
    fn from(value: Artifacts) -> Self {
        value.0
    }
}

impl AsRef<state_v1::ArtifactsStateSnapshot> for Artifacts {
    fn as_ref(&self) -> &state_v1::ArtifactsStateSnapshot {
        &self.0
    }
}

impl AsRef<Self> for Artifacts {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl trogon_decider::StateSnapshot for Artifacts {
    type Payload = state_v1::ArtifactsStateSnapshot;
}

impl trogon_decider_runtime::SnapshotType for Artifacts {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<trogon_decider_runtime::SnapshotTypeName, Self::Error> {
        <state_v1::ArtifactsStateSnapshot as trogon_decider_runtime::SnapshotType>::snapshot_type()
    }
}

fn stream_id(issue_id: &str) -> String {
    format!("artifacts-{issue_id}")
}

#[derive(Clone)]
pub struct ArtifactCommand {
    stream_id: String,
    issue_id: String,
    new_id: String,
    request: ArtifactRequest,
    actor: String,
    now_ms: u64,
    receipt: Option<ArtifactReceipt>,
}

impl ArtifactCommand {
    pub fn new(
        issue_id: String,
        new_id: String,
        request: ArtifactRequest,
        actor: String,
        now_ms: u64,
        key: Option<&str>,
    ) -> Result<Self, ArtifactError> {
        let (edit, with_media) = match &request {
            ArtifactRequest::WithMedia { request, .. } => (request.as_ref(), true),
            other => (other, false),
        };
        match edit {
            ArtifactRequest::WithMedia { .. } => return Err(ArtifactError::Invalid("nested artifact request")),
            ArtifactRequest::Create(content) => {
                validate_artifact_ids(&new_id, &issue_id)?;
                if !with_media {
                    validate_content(content)?;
                }
            }
            ArtifactRequest::Update { patch, .. } if !with_media && patch.name.is_none() && patch.body.is_none() => {
                return Err(ArtifactError::Invalid("empty patch"));
            }
            ArtifactRequest::Move { .. } | ArtifactRequest::Delete { .. } if with_media => {
                return Err(ArtifactError::Invalid("media requires an artifact edit"));
            }
            _ => {}
        }
        let receipt = match key {
            Some(key) => {
                if key.trim().is_empty() || key.len() > 256 {
                    return Err(ArtifactError::Invalid("idempotency key"));
                }
                Some(ArtifactReceipt {
                    key: key.into(),
                    fingerprint: digest::request_fingerprint(&request)
                        .map_err(|_| ArtifactError::Invalid("request fingerprint"))?,
                })
            }
            None => None,
        };
        Ok(Self {
            stream_id: stream_id(&issue_id),
            issue_id,
            new_id,
            request,
            actor,
            now_ms,
            receipt,
        })
    }

    pub fn actor(&self) -> &str {
        &self.actor
    }

    fn outcome(outcome: ArtifactOutcomeCase) -> ArtifactOutcome {
        ArtifactOutcome { outcome: Some(outcome) }
    }

    fn event(&self, uploads: Vec<Upload>, outcome: ArtifactOutcomeCase) -> ArtifactEvent {
        ArtifactEvent {
            task_outputs: Default::default(),
            uploads: uploads
                .into_iter()
                .map(|upload| v1::Upload {
                    name: upload.name,
                    content: upload.content,
                })
                .collect(),
            issue_id: self.issue_id.clone(),
            actor: self.actor.clone(),
            receipt: self
                .receipt
                .as_ref()
                .map(|receipt| v1::ArtifactReceipt {
                    key: receipt.key.clone(),
                    fingerprint: receipt.fingerprint.to_vec(),
                })
                .into(),
            outcome: Self::outcome(outcome).into(),
        }
    }
}

pub fn validate_artifact_ids(id: &str, issue_id: &str) -> Result<(), ArtifactError> {
    if !crate::board::valid_prefixed_ulid(id, "art_") {
        return Err(ArtifactError::Invalid("artifact id"));
    }
    if !crate::board::valid_issue_id(issue_id) {
        return Err(ArtifactError::Invalid("issue id"));
    }
    Ok(())
}

fn create_artifact(
    last_number: u64,
    issue_id: &str,
    new_id: &str,
    actor: &str,
    now_ms: u64,
    content: &NewArtifact,
) -> Result<Artifact, ArtifactError> {
    let number = last_number
        .checked_add(1)
        .ok_or(ArtifactError::Invalid("number overflow"))?;
    Ok(Artifact {
        media: Vec::new(),
        id: new_id.into(),
        number,
        issue_id: issue_id.into(),
        revision: 1,
        creator: actor.into(),
        updated_by: actor.into(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        content: content.clone().into(),
    })
}

impl Decider for ArtifactCommand {
    type StreamId = str;
    type State = Artifacts;
    type Event = ArtifactEvent;
    type DecideError = ArtifactError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: Active<Artifacts>, cmd: &Self) -> Result<Decision<Self>, ArtifactError> {
        let state = state.into_state();
        if let Some(receipt) = &cmd.receipt
            && let Some(previous) = state.applied(&cmd.actor, &receipt.key)
        {
            if previous.fingerprint.as_slice() != receipt.fingerprint {
                return Err(ArtifactError::KeyConflict);
            }
            return Err(ArtifactError::Applied {
                number: previous.number,
                revision: previous.revision,
            });
        }
        state.require_writable()?;
        let (request, media) = match &cmd.request {
            ArtifactRequest::WithMedia { request, change } => (request.as_ref(), Some(change)),
            other => (other, None),
        };
        let mut outcome = match request {
            ArtifactRequest::WithMedia { .. } => {
                return Err(ArtifactError::Invalid("nested artifact request"));
            }
            ArtifactRequest::Move {
                number,
                before,
                expected_order,
            } => {
                let current = state.get(*number)?;
                if Self::State::order_token(&cmd.issue_id, &state.order()) != *expected_order {
                    return Err(ArtifactError::RevisionConflict);
                }
                let next = state.moved_order(*number, *before)?;
                ArtifactOutcomeCase::Moved(Box::new(MovedArtifact {
                    number: *number,
                    revision: current.revision,
                    before: *before,
                    order_token: Self::State::order_token(&cmd.issue_id, &next),
                }))
            }
            ArtifactRequest::Create(content) => ArtifactOutcomeCase::Saved(Box::new(create_artifact(
                state.last_number,
                &cmd.issue_id,
                &cmd.new_id,
                &cmd.actor,
                cmd.now_ms,
                content,
            )?)),
            ArtifactRequest::Update { number, expected, .. } | ArtifactRequest::Delete { number, expected } => {
                let current = state.get(*number)?;
                if expected.is_some_and(|r| r != current.revision) {
                    return Err(ArtifactError::RevisionConflict);
                }
                let revision = current
                    .revision
                    .checked_add(1)
                    .ok_or(ArtifactError::Invalid("revision overflow"))?;
                if let ArtifactRequest::Update { patch, .. } = request {
                    let mut next = current.clone();
                    let content = next.content.get_or_insert_default();
                    if let Some(name) = &patch.name {
                        content.name.clone_from(name);
                    }
                    if let Some(body) = &patch.body {
                        content.body.clone_from(body);
                    }
                    next.revision = revision;
                    next.updated_by.clone_from(&cmd.actor);
                    next.updated_at_ms = cmd.now_ms.max(current.updated_at_ms);
                    ArtifactOutcomeCase::Saved(Box::new(next))
                } else {
                    ArtifactOutcomeCase::Deleted(Box::new(DeletedArtifact {
                        number: *number,
                        revision,
                    }))
                }
            }
        };
        let mut uploads = Vec::new();
        if let ArtifactOutcomeCase::Saved(artifact) = &mut outcome {
            if let Some(change) = media {
                let append_links = artifact.content.body.trim().is_empty()
                    || matches!(
                        request,
                        ArtifactRequest::Update {
                            patch: ArtifactPatch { body: None, .. },
                            ..
                        }
                    );
                uploads = change.apply(artifact, append_links)?;
            }
            if media.is_some() || matches!(request, ArtifactRequest::Update { .. }) {
                validate_content(&artifact.content)?;
            }
        }
        Ok(Decision::event(cmd.event(uploads, outcome)))
    }
}

impl Evolve<ArtifactEvent> for Artifacts {
    type Error = ArtifactError;

    fn evolve(self, event: &ArtifactEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        let outcome = event.outcome.as_option().ok_or(ArtifactError::Invalid("outcome"))?;
        let case = outcome.outcome.as_ref().ok_or(ArtifactError::Invalid("outcome"))?;
        match case {
            ArtifactOutcomeCase::TransferFenced(fence) => {
                if state.transfer_fence.is_some() || state.released_transfers.contains(&fence.transfer_id) {
                    return Err(ArtifactError::TransferFenceConflict);
                }
                state.0.transfer_fence = Some(fence.transfer_id.clone());
                return Ok(state);
            }
            ArtifactOutcomeCase::TransferReleased(release) => {
                if state
                    .transfer_fence
                    .as_ref()
                    .is_some_and(|id| id != &release.transfer_id)
                    || state.released_transfers.contains(&release.transfer_id)
                {
                    return Err(ArtifactError::TransferFenceConflict);
                }
                state.0.transfer_fence = None;
                state.0.released_transfers.push(release.transfer_id.clone());
                return Ok(state);
            }
            _ => state.require_writable()?,
        }
        let (number, revision) = outcome.version().map_err(|_| ArtifactError::Invalid("outcome"))?;
        match case {
            ArtifactOutcomeCase::Saved(artifact) => {
                validate_artifact_ids(&artifact.id, &artifact.issue_id)?;
                state.0.last_number = state.0.last_number.max(number);
                if artifact.revision == 1
                    && let Some(order) = state.order_numbers_mut()
                {
                    order.push(number);
                }
                state.upsert_active((**artifact).clone());
            }
            ArtifactOutcomeCase::Deleted(_) => {
                state.0.active.retain(|artifact| artifact.number != number);
                if let Some(order) = state.order_numbers_mut() {
                    order.retain(|n| *n != number);
                }
            }
            ArtifactOutcomeCase::TransferFenced(_) | ArtifactOutcomeCase::TransferReleased(_) => unreachable!(),
            ArtifactOutcomeCase::Moved(moved) => {
                state.set_order(state.moved_order(number, moved.before)?);
            }
        }
        if let Some(receipt) = event.task_outputs.as_option() {
            state.0.task_outputs.push(receipt.clone());
        }
        if let Some(receipt) = event.receipt.as_option() {
            state.record_applied(event.actor.clone(), receipt, number, revision);
        }
        Ok(state)
    }
}

impl Terminal for Artifacts {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

impl From<v1::Upload> for Upload {
    fn from(value: v1::Upload) -> Self {
        Self {
            name: value.name,
            content: value.content,
        }
    }
}

#[cfg(test)]
mod tests;
