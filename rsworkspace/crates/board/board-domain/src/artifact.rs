use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
pub mod media;
use crate::issue_form::Upload;
use media::{ArtifactMedia, MediaChange};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, WritePrecondition,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    #[default]
    Generic,
    Link,
    Plan,
    EmbeddedHtml,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewArtifact {
    pub kind: ArtifactKind,
    pub name: String,
    pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactPatch {
    pub name: Option<String>,
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<ArtifactMedia>,
    pub id: String,
    pub number: u64,
    pub issue_id: String,
    pub revision: u64,
    pub creator: String,
    pub updated_by: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(flatten)]
    pub content: NewArtifact,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ArtifactError {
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

impl NewArtifact {
    fn validate(&self) -> Result<(), ArtifactError> {
        if self.name.trim().is_empty() || self.name.len() > 1024 {
            return Err(ArtifactError::Invalid("name"));
        }
        if self.body.trim().is_empty() || self.body.len() > 256 * 1024 {
            return Err(ArtifactError::Invalid("body"));
        }
        Ok(())
    }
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtifactOutcome {
    Saved(Box<Artifact>),
    Deleted {
        number: u64,
        revision: u64,
    },
    Moved {
        number: u64,
        revision: u64,
        before: Option<u64>,
        order_token: String,
    },
}

impl ArtifactOutcome {
    pub fn version(&self) -> (u64, u64) {
        match self {
            Self::Saved(a) => (a.number, a.revision),
            Self::Deleted { number, revision } | Self::Moved { number, revision, .. } => (*number, *revision),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactReceipt {
    pub key: String,
    pub fingerprint: [u8; 32],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactEvent {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uploads: Vec<Upload>,
    pub issue_id: String,
    pub actor: String,
    pub receipt: Option<ArtifactReceipt>,
    pub outcome: ArtifactOutcome,
}

impl ArtifactEvent {
    pub fn kind(&self) -> &'static str {
        match &self.outcome {
            ArtifactOutcome::Saved(a) if a.revision == 1 => "issue.artifact_created",
            ArtifactOutcome::Saved(_) => "issue.artifact_updated",
            ArtifactOutcome::Deleted { .. } => "issue.artifact_deleted",
            ArtifactOutcome::Moved { .. } => "issue.artifact_moved",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Applied {
    fingerprint: [u8; 32],
    number: u64,
    revision: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Artifacts {
    last_number: u64,
    #[serde(default)]
    order: Option<Vec<u64>>,
    active: BTreeMap<u64, Artifact>,
    applied: BTreeMap<String, BTreeMap<String, Applied>>,
}

impl Artifacts {
    pub fn order(&self) -> Vec<u64> {
        self.order
            .clone()
            .unwrap_or_else(|| self.active.keys().copied().collect())
    }
    pub fn order_token(issue: &str, numbers: &[u64]) -> String {
        let mut digest = Sha256::new();
        digest.update(issue.as_bytes());
        for number in numbers {
            digest.update(number.to_be_bytes());
        }
        hex::encode(digest.finalize())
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
    pub fn get(&self, number: u64) -> Result<&Artifact, ArtifactError> {
        self.active.get(&number).ok_or(ArtifactError::Missing)
    }
    pub fn list(self) -> Vec<Artifact> {
        self.active.into_values().collect()
    }
}

pub struct ArtifactCommand {
    pub stream_id: String,
    pub issue_id: String,
    pub new_id: String,
    pub request: ArtifactRequest,
    pub actor: String,
    pub now_ms: u64,
    pub receipt: Option<ArtifactReceipt>,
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
    fn decide(state: &Artifacts, cmd: &Self) -> Result<Decision<Self>, ArtifactError> {
        if let Some(receipt) = &cmd.receipt
            && let Some(previous) = state.applied.get(&cmd.actor).and_then(|r| r.get(&receipt.key))
        {
            if previous.fingerprint != receipt.fingerprint {
                return Err(ArtifactError::KeyConflict);
            }
            return Err(ArtifactError::Applied {
                number: previous.number,
                revision: previous.revision,
            });
        }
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
                ArtifactOutcome::Moved {
                    number: *number,
                    revision: current.revision,
                    before: *before,
                    order_token: Self::State::order_token(&cmd.issue_id, &next),
                }
            }
            ArtifactRequest::Create(content) => {
                let number = state
                    .last_number
                    .checked_add(1)
                    .ok_or(ArtifactError::Invalid("number overflow"))?;
                ArtifactOutcome::Saved(Box::new(Artifact {
                    media: Vec::new(),
                    id: cmd.new_id.clone(),
                    number,
                    issue_id: cmd.issue_id.clone(),
                    revision: 1,
                    creator: cmd.actor.clone(),
                    updated_by: cmd.actor.clone(),
                    created_at_ms: cmd.now_ms,
                    updated_at_ms: cmd.now_ms,
                    content: content.clone(),
                }))
            }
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
                    if patch.name.is_none() && patch.body.is_none() && media.is_none() {
                        return Err(ArtifactError::Invalid("empty patch"));
                    }
                    let mut next = current.clone();
                    if let Some(name) = &patch.name {
                        next.content.name.clone_from(name)
                    }
                    if let Some(body) = &patch.body {
                        next.content.body.clone_from(body)
                    }
                    next.revision = revision;
                    next.updated_by.clone_from(&cmd.actor);
                    next.updated_at_ms = cmd.now_ms.max(current.updated_at_ms);
                    ArtifactOutcome::Saved(Box::new(next))
                } else {
                    ArtifactOutcome::Deleted {
                        number: *number,
                        revision,
                    }
                }
            }
        };
        let mut uploads = Vec::new();
        if let ArtifactOutcome::Saved(artifact) = &mut outcome {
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
            artifact.content.validate()?;
        } else if media.is_some() {
            return Err(ArtifactError::Invalid("media requires an artifact edit"));
        }
        Ok(Decision::event(ArtifactEvent {
            uploads,
            issue_id: cmd.issue_id.clone(),
            actor: cmd.actor.clone(),
            receipt: cmd.receipt.clone(),
            outcome,
        }))
    }
}

impl Evolve<ArtifactEvent> for Artifacts {
    type Error = ArtifactError;
    fn evolve(mut self, event: &ArtifactEvent) -> Result<Self, Self::Error> {
        let (number, revision) = event.outcome.version();
        match &event.outcome {
            ArtifactOutcome::Saved(artifact) => {
                self.last_number = self.last_number.max(number);
                if artifact.revision == 1
                    && let Some(order) = &mut self.order
                {
                    order.push(number);
                }
                self.active.insert(number, (**artifact).clone());
            }
            ArtifactOutcome::Deleted { .. } => {
                self.active.remove(&number);
                if let Some(order) = &mut self.order {
                    order.retain(|n| *n != number);
                }
            }
            ArtifactOutcome::Moved { before, .. } => {
                self.order = Some(self.moved_order(number, *before)?);
            }
        }
        if let Some(receipt) = &event.receipt {
            self.applied.entry(event.actor.clone()).or_default().insert(
                receipt.key.clone(),
                Applied {
                    fingerprint: receipt.fingerprint,
                    number,
                    revision,
                },
            );
        }
        Ok(self)
    }
}
impl trogon_decider::StateSnapshot for Artifacts {
    type Payload = Self;
}
impl AsRef<Self> for Artifacts {
    fn as_ref(&self) -> &Self {
        self
    }
}
impl trogon_decider_runtime::SnapshotType for Artifacts {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;
    fn snapshot_type() -> Result<trogon_decider_runtime::SnapshotTypeName, Self::Error> {
        trogon_decider_runtime::SnapshotTypeName::new("board.issue_artifacts.v1")
    }
}

impl trogon_decider_runtime::SnapshotPayloadEncode for Artifacts {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl trogon_decider_runtime::SnapshotPayloadDecode for Artifacts {
    type Error = serde_json::Error;

    fn decode(payload: trogon_decider_runtime::SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        serde_json::from_slice(payload.payload)
    }
}
impl trogon_decider_runtime::EventIdentity for ArtifactEvent {}
impl EventType for ArtifactEvent {
    type Error = std::convert::Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(self.kind())
    }
}
impl EventEncode for ArtifactEvent {
    type Error = serde_json::Error;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}
impl EventDecode for ArtifactEvent {
    type Error = serde_json::Error;
    fn decode(stored: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        if !matches!(
            stored.event_type,
            "issue.artifact_created" | "issue.artifact_updated" | "issue.artifact_deleted" | "issue.artifact_moved"
        ) {
            return Ok(EventDecodeOutcome::Skipped);
        }
        let event: Self = serde_json::from_slice(stored.payload)?;
        if event.kind() != stored.event_type {
            return Err(serde::de::Error::custom("artifact event type mismatch"));
        }
        Ok(EventDecodeOutcome::Decoded(event))
    }
}
