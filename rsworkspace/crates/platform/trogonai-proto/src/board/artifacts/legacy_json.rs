//! Artifact journal records written before artifacts moved to protobuf.
//!
//! These shapes mirror the serde JSON that earlier releases stored for each
//! artifact event. Field names, field order, enum spellings, and serde
//! attributes must not change: stored journals and idempotency digests depend
//! on the exact bytes.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

use super::{ArtifactOutcomeCase, v1};

/// Artifact kind as spelled by the legacy JSON encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    #[default]
    Generic,
    Link,
    Plan,
    EmbeddedHtml,
}

/// Caller-supplied artifact content in the legacy JSON encoding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewArtifact {
    pub kind: ArtifactKind,
    pub name: String,
    pub body: String,
}

/// Stored artifact attachment in the legacy JSON encoding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactMedia {
    pub id: String,
    pub name: String,
    pub content_type: String,
    pub size: u32,
    pub uploaded_revision: u64,
}

#[derive(Debug, Deserialize)]
struct Artifact {
    #[serde(default)]
    media: Vec<ArtifactMedia>,
    id: String,
    number: u64,
    issue_id: String,
    revision: u64,
    creator: String,
    updated_by: String,
    created_at_ms: u64,
    updated_at_ms: u64,
    #[serde(flatten)]
    content: NewArtifact,
}

#[derive(Debug, Deserialize)]
struct ArtifactReceipt {
    key: String,
    fingerprint: [u8; 32],
}

#[derive(Debug, Deserialize)]
enum ArtifactOutcome {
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

#[derive(Debug, Deserialize)]
struct Upload {
    name: String,
    #[serde(deserialize_with = "base64_bytes")]
    content: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct ArtifactEvent {
    #[serde(default)]
    uploads: Vec<Upload>,
    issue_id: String,
    actor: String,
    receipt: Option<ArtifactReceipt>,
    outcome: ArtifactOutcome,
}

/// A stored legacy JSON artifact record could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LegacyArtifactEventError {
    #[error("invalid legacy artifact JSON: {0}")]
    Json(#[source] serde_json::Error),
    #[error("legacy artifact event type {stored} does not match its {decoded} payload")]
    KindMismatch { stored: String, decoded: &'static str },
}

fn base64_bytes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    STANDARD.decode(String::deserialize(d)?).map_err(D::Error::custom)
}

impl ArtifactOutcome {
    const fn kind(&self) -> &'static str {
        match self {
            Self::Saved(artifact) if artifact.revision == 1 => "issue.artifact_created",
            Self::Saved(_) => "issue.artifact_updated",
            Self::Deleted { .. } => "issue.artifact_deleted",
            Self::Moved { .. } => "issue.artifact_moved",
        }
    }
}

/// Decodes a legacy JSON artifact record, or returns `None` when `event_type`
/// was never written by the legacy encoding.
pub fn decode_event(event_type: &str, payload: &[u8]) -> Option<Result<v1::ArtifactEvent, LegacyArtifactEventError>> {
    if !matches!(
        event_type,
        "issue.artifact_created" | "issue.artifact_updated" | "issue.artifact_deleted" | "issue.artifact_moved"
    ) {
        return None;
    }
    Some(
        serde_json::from_slice::<ArtifactEvent>(payload)
            .map_err(LegacyArtifactEventError::Json)
            .and_then(|event| {
                let decoded = event.outcome.kind();
                if decoded == event_type {
                    Ok(event.into())
                } else {
                    Err(LegacyArtifactEventError::KindMismatch {
                        stored: event_type.to_owned(),
                        decoded,
                    })
                }
            }),
    )
}

impl From<ArtifactKind> for v1::ArtifactKind {
    fn from(value: ArtifactKind) -> Self {
        match value {
            ArtifactKind::Generic => Self::ARTIFACT_KIND_GENERIC,
            ArtifactKind::Link => Self::ARTIFACT_KIND_LINK,
            ArtifactKind::Plan => Self::ARTIFACT_KIND_PLAN,
            ArtifactKind::EmbeddedHtml => Self::ARTIFACT_KIND_EMBEDDED_HTML,
        }
    }
}

impl From<v1::ArtifactKind> for ArtifactKind {
    fn from(value: v1::ArtifactKind) -> Self {
        match value {
            v1::ArtifactKind::ARTIFACT_KIND_GENERIC => Self::Generic,
            v1::ArtifactKind::ARTIFACT_KIND_LINK => Self::Link,
            v1::ArtifactKind::ARTIFACT_KIND_PLAN => Self::Plan,
            v1::ArtifactKind::ARTIFACT_KIND_EMBEDDED_HTML => Self::EmbeddedHtml,
        }
    }
}

impl From<NewArtifact> for v1::NewArtifact {
    fn from(value: NewArtifact) -> Self {
        Self {
            kind: value.kind.into(),
            name: value.name,
            body: value.body,
        }
    }
}

impl From<&v1::NewArtifact> for NewArtifact {
    fn from(value: &v1::NewArtifact) -> Self {
        Self {
            kind: value.kind.into(),
            name: value.name.clone(),
            body: value.body.clone(),
        }
    }
}

impl From<ArtifactMedia> for v1::ArtifactMedia {
    fn from(value: ArtifactMedia) -> Self {
        Self {
            id: value.id,
            name: value.name,
            content_type: value.content_type,
            size: value.size,
            uploaded_revision: value.uploaded_revision,
        }
    }
}

impl From<&v1::ArtifactMedia> for ArtifactMedia {
    fn from(value: &v1::ArtifactMedia) -> Self {
        Self {
            id: value.id.clone(),
            name: value.name.clone(),
            content_type: value.content_type.clone(),
            size: value.size,
            uploaded_revision: value.uploaded_revision,
        }
    }
}

impl From<Artifact> for v1::Artifact {
    fn from(value: Artifact) -> Self {
        Self {
            media: value.media.into_iter().map(Into::into).collect(),
            id: value.id,
            number: value.number,
            issue_id: value.issue_id,
            revision: value.revision,
            creator: value.creator,
            updated_by: value.updated_by,
            created_at_ms: value.created_at_ms,
            updated_at_ms: value.updated_at_ms,
            content: v1::NewArtifact::from(value.content).into(),
        }
    }
}

impl From<ArtifactOutcome> for ArtifactOutcomeCase {
    fn from(value: ArtifactOutcome) -> Self {
        match value {
            ArtifactOutcome::Saved(artifact) => Self::Saved(Box::new((*artifact).into())),
            ArtifactOutcome::Deleted { number, revision } => {
                Self::Deleted(Box::new(v1::DeletedArtifact { number, revision }))
            }
            ArtifactOutcome::Moved {
                number,
                revision,
                before,
                order_token,
            } => Self::Moved(Box::new(v1::MovedArtifact {
                number,
                revision,
                before,
                order_token,
            })),
        }
    }
}

impl From<ArtifactEvent> for v1::ArtifactEvent {
    fn from(value: ArtifactEvent) -> Self {
        Self {
            uploads: value
                .uploads
                .into_iter()
                .map(|upload| v1::Upload {
                    name: upload.name,
                    content: upload.content,
                })
                .collect(),
            issue_id: value.issue_id,
            actor: value.actor,
            receipt: value
                .receipt
                .map(|receipt| v1::ArtifactReceipt {
                    key: receipt.key,
                    fingerprint: receipt.fingerprint.to_vec(),
                })
                .into(),
            outcome: v1::ArtifactOutcome {
                outcome: Some(value.outcome.into()),
            }
            .into(),
            task_outputs: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests;
