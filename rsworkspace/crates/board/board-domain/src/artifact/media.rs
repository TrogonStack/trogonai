use super::{Artifact, ArtifactError, ArtifactKind};
use crate::issue_form::{MAX_FILE_BYTES, MAX_FILES, MAX_UPLOAD_BYTES, Upload};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactMedia {
    pub id: String,
    pub name: String,
    pub content_type: String,
    pub size: u32,
    pub uploaded_revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum MediaChange {
    Attach(Vec<Upload>),
    Restore(Vec<ArtifactMedia>),
}

fn media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.get(4..8) == Some(b"ftyp") {
        Some("video/mp4")
    } else if bytes.starts_with(b"\x1a\x45\xdf\xa3") {
        Some("video/webm")
    } else {
        None
    }
}

impl MediaChange {
    pub(super) fn apply(&self, artifact: &mut Artifact, append_links: bool) -> Result<Vec<Upload>, ArtifactError> {
        if !matches!(artifact.content.kind, ArtifactKind::Generic | ArtifactKind::Plan) {
            return Err(ArtifactError::Invalid("media requires a Markdown note or plan"));
        }
        let files = match self {
            Self::Attach(files) => files,
            Self::Restore(media) => {
                artifact.media.clone_from(media);
                return Ok(Vec::new());
            }
        };
        if files.is_empty()
            || files.len() > MAX_FILES
            || files.iter().map(|f| f.content.len()).sum::<usize>() > MAX_UPLOAD_BYTES
        {
            return Err(ArtifactError::Invalid(
                "expected one to eight files totaling at most 512 KiB",
            ));
        }
        let mut names = BTreeSet::new();
        for file in files {
            if file.content.len() > MAX_FILE_BYTES
                || file.name.trim().is_empty()
                || file.name.len() > 255
                || matches!(file.name.as_str(), "." | "..")
                || file.name.contains(['/', '\\'])
                || file.name.chars().any(char::is_control)
                || !names.insert(&file.name)
            {
                return Err(ArtifactError::Invalid(
                    "invalid or repeated filename, or file exceeds 256 KiB",
                ));
            }
            let kind = media_type(&file.content).ok_or(ArtifactError::Invalid(
                "expected PNG, JPEG, GIF, WebP, MP4 or WebM media",
            ))?;
            let id = hex::encode(
                Sha256::new()
                    .chain_update(file.name.as_bytes())
                    .chain_update([0])
                    .chain_update(&file.content)
                    .finalize(),
            );
            if append_links {
                let name = file.name.replace('\\', "\\\\").replace('[', "\\[").replace(']', "\\]");
                if !artifact.content.body.is_empty() {
                    artifact.content.body.push_str("\n\n");
                }
                artifact.content.body.push_str(&format!("![{name}](board-media:{id})"));
            }
            artifact.media.retain(|m| m.name != file.name);
            artifact.media.push(ArtifactMedia {
                id,
                name: file.name.clone(),
                content_type: kind.into(),
                size: file.content.len() as u32,
                uploaded_revision: artifact.revision,
            });
        }
        if artifact.media.len() > MAX_FILES {
            return Err(ArtifactError::Invalid("at most eight attachments per artifact"));
        }
        Ok(files.clone())
    }
}
