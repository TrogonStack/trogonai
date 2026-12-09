//! Idempotency digests over the legacy JSON shape of artifact requests.
//!
//! Stored create receipts and completed task outputs hold SHA-256 digests of
//! the serde JSON that earlier releases produced. These views reproduce those
//! bytes exactly, so an identical retry after the protobuf migration still
//! matches. Variant names, field names, and field order must not change.

use serde::Serialize;
use sha2::{Digest, Sha256};
use trogonai_proto::board::artifacts::legacy_json::{ArtifactMedia, NewArtifact};

use super::media::MediaChange;
use super::{ArtifactPatch, ArtifactRequest};
use crate::issue_form::Upload;

#[derive(Serialize)]
enum LegacyArtifactRequest<'a> {
    WithMedia {
        request: Box<Self>,
        change: LegacyMediaChange<'a>,
    },
    Create(NewArtifact),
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
enum LegacyMediaChange<'a> {
    Attach(&'a [Upload]),
    Restore(Vec<ArtifactMedia>),
}

impl<'a> From<&'a ArtifactRequest> for LegacyArtifactRequest<'a> {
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

impl<'a> From<&'a MediaChange> for LegacyMediaChange<'a> {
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

/// SHA-256 of the request's legacy JSON, used as the idempotency receipt fingerprint.
pub fn request_fingerprint(request: &ArtifactRequest) -> Result<[u8; 32], serde_json::Error> {
    digest(&LegacyArtifactRequest::from(request))
}

/// SHA-256 of the outputs' legacy JSON, used to match a retried task completion.
pub fn outputs_digest(outputs: &[super::NewArtifact]) -> Result<[u8; 32], serde_json::Error> {
    digest(&outputs.iter().map(NewArtifact::from).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests;
