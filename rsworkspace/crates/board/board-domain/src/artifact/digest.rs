//! Idempotency digests over a canonical JSON view of artifact requests.
//!
//! Create receipts hold SHA-256 digests of these views, so an identical retry
//! matches its first attempt. Variant names, field names, and field order
//! define the digest and must stay stable.

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::media::MediaChange;
use super::{ArtifactPatch, ArtifactRequest, v1};
use crate::issue_form::Upload;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ArtifactKind {
    Generic,
    Link,
    Plan,
    EmbeddedHtml,
}

#[derive(Serialize)]
struct NewArtifact<'a> {
    kind: ArtifactKind,
    name: &'a str,
    body: &'a str,
}

#[derive(Serialize)]
struct ArtifactMedia<'a> {
    id: &'a str,
    name: &'a str,
    content_type: &'a str,
    size: u32,
    uploaded_revision: u64,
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

impl<'a> From<&'a v1::NewArtifact> for NewArtifact<'a> {
    fn from(value: &'a v1::NewArtifact) -> Self {
        Self {
            kind: value.kind.into(),
            name: &value.name,
            body: &value.body,
        }
    }
}

impl<'a> From<&'a v1::ArtifactMedia> for ArtifactMedia<'a> {
    fn from(value: &'a v1::ArtifactMedia) -> Self {
        Self {
            id: &value.id,
            name: &value.name,
            content_type: &value.content_type,
            size: value.size,
            uploaded_revision: value.uploaded_revision,
        }
    }
}

#[derive(Serialize)]
enum RequestView<'a> {
    WithMedia {
        request: Box<Self>,
        change: MediaChangeView<'a>,
    },
    Create(NewArtifact<'a>),
    Move {
        number: u64,
        before: Option<u64>,
        expected_order: &'a str,
    },
    Update {
        number: u64,
        expected: Option<u64>,
        patch: &'a ArtifactPatch,
    },
    Delete {
        number: u64,
        expected: Option<u64>,
    },
}

#[derive(Serialize)]
enum MediaChangeView<'a> {
    Attach(&'a [Upload]),
    Restore(Vec<ArtifactMedia<'a>>),
}

impl<'a> From<&'a ArtifactRequest> for RequestView<'a> {
    fn from(value: &'a ArtifactRequest) -> Self {
        match value {
            ArtifactRequest::WithMedia { request, change } => Self::WithMedia {
                request: Box::new(request.as_ref().into()),
                change: change.into(),
            },
            ArtifactRequest::Create(content) => Self::Create(content.into()),
            ArtifactRequest::Move {
                number,
                before,
                expected_order,
            } => Self::Move {
                number: *number,
                before: *before,
                expected_order,
            },
            ArtifactRequest::Update {
                number,
                expected,
                patch,
            } => Self::Update {
                number: *number,
                expected: *expected,
                patch,
            },
            ArtifactRequest::Delete { number, expected } => Self::Delete {
                number: *number,
                expected: *expected,
            },
        }
    }
}

impl<'a> From<&'a MediaChange> for MediaChangeView<'a> {
    fn from(value: &'a MediaChange) -> Self {
        match value {
            MediaChange::Attach(uploads) => Self::Attach(uploads),
            MediaChange::Restore(media) => Self::Restore(media.iter().map(Into::into).collect()),
        }
    }
}

fn digest(value: &impl Serialize) -> Result<[u8; 32], serde_json::Error> {
    Ok(Sha256::digest(serde_json::to_vec(value)?).into())
}

/// SHA-256 of the request's canonical JSON, used as the idempotency receipt fingerprint.
pub fn request_fingerprint(request: &ArtifactRequest) -> Result<[u8; 32], serde_json::Error> {
    digest(&RequestView::from(request))
}

#[cfg(test)]
mod tests;
