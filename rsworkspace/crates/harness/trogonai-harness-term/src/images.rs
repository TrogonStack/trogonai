//! Host image artifacts for the terminal guest.
//!
//! A pasted image is captured through the host image service, which verifies
//! the bytes and keeps them. The attachment remembers that artifact, and
//! letting go of the attachment asks the host to release it. A path that is
//! not one of these artifacts is left alone: the guest has no filesystem of
//! its own to delete a native snapshot from.

use crate::constants::PREFIX;
use trogonai_harness_images::snapshot::SnapshotDiscarder;
use trogonai_harness_images::{VerifiedSnapshot, discard_unreferenced_snapshots};
use trogonai_harness_types::chat::ImageAttachment;

use crate::bindings::trogonstack::trogonai::{artifacts, images};

pub(crate) struct SubmittedImages {
    pub attachments: Vec<ImageAttachment>,
    pub snapshots: Vec<VerifiedSnapshot>,
    ownership: SnapshotOwnership,
}

struct SnapshotOwnership(Vec<ImageAttachment>);

impl Drop for SnapshotOwnership {
    fn drop(&mut self) {
        discard_unreferenced_snapshots(&HostImageSnapshots, &self.0, &[]);
    }
}

impl SubmittedImages {
    pub(crate) async fn load(attachments: &[ImageAttachment]) -> Result<Self, String> {
        let mut snapshots = Vec::with_capacity(attachments.len());
        let mut total = 0_usize;
        for attachment in attachments {
            let snapshot = load_snapshot(attachment).await?;
            total = total
                .checked_add(snapshot.bytes().len())
                .filter(|total| *total <= trogonai_harness_images::MAX_IMAGE_BYTES)
                .ok_or_else(|| "the submitted images are too large".to_owned())?;
            snapshots.push(snapshot);
        }
        Ok(Self {
            attachments: attachments.to_vec(),
            snapshots,
            ownership: SnapshotOwnership(attachments.to_vec()),
        })
    }

    pub(crate) fn into_parts(self) -> (Vec<ImageAttachment>, Vec<VerifiedSnapshot>) {
        let Self {
            attachments,
            snapshots,
            ownership,
        } = self;
        drop(ownership);
        (attachments, snapshots)
    }
}

async fn load_snapshot(attachment: &ImageAttachment) -> Result<VerifiedSnapshot, String> {
    let reference = attachment
        .snapshot_path
        .as_deref()
        .and_then(decode_snapshot)
        .ok_or_else(|| "the image has no captured snapshot".to_owned())?;
    let read = async {
        let scope = artifacts::current_scope().await?;
        let verified = images::load(&scope, reference).await?;
        if verified.byte_length > trogonai_harness_images::MAX_IMAGE_BYTES as u64 {
            return Err(artifacts::ArtifactError::TooLarge);
        }
        let artifact = scope.open(verified.artifact).await?;
        let chunk = artifact
            .read(0, trogonai_harness_images::MAX_IMAGE_BYTES as u32)
            .await?;
        if !chunk.end
            || chunk.offset != 0
            || chunk.next_offset != verified.byte_length
            || chunk.total_bytes != verified.byte_length
            || chunk.bytes.len() as u64 != verified.byte_length
        {
            return Err(artifacts::ArtifactError::InvalidRange);
        }
        Ok(chunk.bytes)
    };
    let bytes = read.await.map_err(|_| "the captured image is unavailable".to_owned())?;
    VerifiedSnapshot::verify(attachment, bytes).map_err(|error| error.to_string())
}

/// Discards host image artifacts the terminal guest captured.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HostImageSnapshots;

impl SnapshotDiscarder for HostImageSnapshots {
    fn discard(&self, path: &str) {
        let Some(reference) = decode_snapshot(path) else {
            return;
        };
        let _ = wit_bindgen::rt::async_support::block_on(async {
            let scope = artifacts::current_scope().await?;
            images::discard(&scope, reference).await
        });
    }
}

/// Captures `attachment` into the host image service when its path is inside
/// this workspace.
///
/// A service that is not available leaves the attachment as it was. A path
/// outside the workspace is not this service's to read.
pub(crate) async fn capture(workspace_root: &str, attachment: &mut ImageAttachment) -> Result<(), String> {
    let Some(relative) = workspace_relative(workspace_root, &attachment.path) else {
        return Ok(());
    };
    let scope = match artifacts::current_scope().await {
        Ok(scope) => scope,
        Err(_) => return Ok(()),
    };
    let source = images::ImageSource::WorkspaceFile(images::WorkspaceFileSource {
        workspace: images::WorkspaceId {
            value: workspace_root.to_owned(),
        },
        path: images::RelativePath { value: relative },
    });
    match images::capture(&scope, source).await {
        Ok(verified) => {
            attachment.media_type = verified.media_type;
            attachment.snapshot_sha256 = Some(trogonai_harness_types::hex::encode(&verified.sha256));
            attachment.snapshot_path = Some(encode_snapshot(&verified.artifact));
            Ok(())
        }
        Err(artifacts::ArtifactError::Unsupported | artifacts::ArtifactError::Unavailable) => Ok(()),
        Err(_) => Err("the image could not be captured".to_owned()),
    }
}

pub(crate) fn encode_snapshot(reference: &artifacts::ArtifactRef) -> String {
    let mut encoded = String::from(PREFIX);
    encoded.push_str(&reference.scope_id.value);
    encoded.push('\t');
    encoded.push_str(&reference.id.value);
    encoded.push('\t');
    encoded.push_str(format_name(reference.format));
    encoded.push('\t');
    encoded.push_str(&reference.media_type);
    encoded.push('\t');
    encoded.push_str(&reference.byte_length.to_string());
    encoded.push('\t');
    encoded.push_str(&trogonai_harness_types::hex::encode(&reference.sha256));
    encoded.push('\t');
    match reference.expires_at_millis {
        Some(expires) => encoded.push_str(&expires.to_string()),
        None => encoded.push('-'),
    }
    encoded
}

pub(crate) fn decode_snapshot(path: &str) -> Option<artifacts::ArtifactRef> {
    let rest = path.strip_prefix(PREFIX)?;
    let mut fields = rest.split('\t');
    let scope = fields.next()?;
    let id = fields.next()?;
    let format = parse_format(fields.next()?)?;
    let media_type = fields.next()?.to_owned();
    let byte_length = fields.next()?.parse().ok()?;
    let sha256 = trogonai_harness_types::hex::decode(fields.next()?)?;
    let expires = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    let expires_at_millis = if expires == "-" {
        None
    } else {
        Some(expires.parse().ok()?)
    };
    Some(artifacts::ArtifactRef {
        id: artifacts::ArtifactId { value: id.to_owned() },
        scope_id: artifacts::ArtifactScopeId {
            value: scope.to_owned(),
        },
        format,
        media_type,
        byte_length,
        sha256,
        expires_at_millis,
    })
}

fn workspace_relative(root: &str, path: &str) -> Option<String> {
    let root = root.trim_end_matches('/');
    let relative = if let Some(stripped) = path.strip_prefix(root) {
        stripped.trim_start_matches('/')
    } else if path.starts_with('/') {
        return None;
    } else {
        path
    };
    if relative.is_empty() || relative.split('/').any(|part| part.is_empty() || part == "..") {
        return None;
    }
    Some(relative.to_owned())
}

fn format_name(format: artifacts::Format) -> &'static str {
    match format {
        artifacts::Format::TrogonaiRichContentV1 => "trogonai-rich-content-v1",
        artifacts::Format::Binary => "binary",
    }
}

fn parse_format(name: &str) -> Option<artifacts::Format> {
    match name {
        "trogonai-rich-content-v1" => Some(artifacts::Format::TrogonaiRichContentV1),
        "binary" => Some(artifacts::Format::Binary),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
