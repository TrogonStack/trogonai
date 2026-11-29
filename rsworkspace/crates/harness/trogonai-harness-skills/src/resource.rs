//! Reading one file out of a skill's directory, and no further.
//!
//! A skill names its own resources, and the model relays that name, so the name
//! is not trusted. It is walked one segment at a time, nothing is followed, and
//! nothing above the skill's own directory is reachable, because a skill that
//! could name its way out of its directory would be a way to read any file the
//! agent can reach by getting a skill installed.
//!
//! The read is bounded twice over. A file-byte ceiling says how much of a
//! resource may be pulled in at all, and an emergency ceiling says how much may
//! be looked at even to decide whether it is text, so a file too large to hold
//! is refused rather than held.

use std::path::{Path, PathBuf};

use trogonai_harness_config::context_limits::{EMERGENCY_CEILING_BYTES, Resolved};
use trogonai_harness_host::{CancelToken, FileSystem, FsError};
use trogonai_harness_text::boundary::line_safe_prefix;
use trogonai_harness_types::{ContentHash, ContentHasher, FileKind};

use crate::content::SkillResourceRead;
use crate::contract::{MAX_FRONTMATTER_BYTES, SkillMetadataResult, parse_skill_file, resolve_metadata};
use crate::diagnostic::{resource_is_skill_file, skill_resource_segments};

mod constants;
use constants::{READ_CHUNK_BYTES, SKILL_FILE_NAME, VALIDATION_CHUNK_BYTES};

/// Why a skill resource could not be handed over.
///
/// Each arm says what happened rather than naming the error, because the one
/// caller that turns this into text is a tool whose text goes to the model. The
/// reference prints `@errorName`, which reads as `FileNotFound` at the far end
/// and leaves the model to guess whether the skill, the resource, or the path
/// was the thing that was wrong.
#[derive(Debug, thiserror::Error)]
pub enum SkillResourceError {
    /// The name does not describe a file inside the skill's own directory.
    #[error("the resource name does not point inside the skill's own directory")]
    InvalidPath,
    /// The name reached something that is not a plain file.
    #[error("the resource name does not reach a file")]
    NotAFile,
    /// The file is larger than this machine can address.
    #[error("the resource is larger than this machine can address")]
    TooLarge,
    /// The file is not text, so relaying it would corrupt the conversation.
    #[error("the resource is not text")]
    Binary,
    /// The skill's primary file changed after it was validated.
    #[error("the skill resource changed after validation")]
    ResourceChanged,
    /// The file system refused or failed.
    #[error("the resource could not be read: {0}")]
    Unreadable(FsError),
    /// The caller stopped the read before it finished.
    #[error("the call was cancelled while the resource was being read")]
    Cancelled,
}

impl From<FsError> for SkillResourceError {
    fn from(error: FsError) -> Self {
        Self::Unreadable(error)
    }
}

/// Where a resource name points, when it points inside the skill at all.
///
/// The name is parsed into segments rather than joined and then inspected,
/// because `..` is only a traversal after the path has been resolved, and by
/// then the check would be against whatever the file system made of it rather
/// than against what was asked for.
///
/// # Errors
///
/// Returns [`SkillResourceError::InvalidPath`] when the name does not describe
/// a file inside the skill's own directory.
pub fn skill_resource_path(directory: &Path, resource: &str) -> Result<PathBuf, SkillResourceError> {
    let segments = skill_resource_segments(resource).map_err(|_| SkillResourceError::InvalidPath)?;
    let mut path = directory.to_path_buf();
    for segment in segments {
        path.push(segment);
    }
    Ok(path)
}

/// The resource's path, once every step of the way has been shown to be real.
///
/// A symlink anywhere along the way is refused rather than followed. Following
/// one would let a skill point at a file outside its directory while every
/// segment of the name still looked ordinary.
pub async fn open_skill_resource(
    files: &dyn FileSystem,
    directory: &Path,
    resource: &str,
) -> Result<PathBuf, SkillResourceError> {
    if resource_is_skill_file(resource) {
        return Ok(directory.join(SKILL_FILE_NAME));
    }

    let path = skill_resource_path(directory, resource)?;
    let mut walked = directory.to_path_buf();
    let depth = path.components().count() - directory.components().count();
    for (index, component) in path.components().skip(directory.components().count()).enumerate() {
        walked.push(component);
        let identity = files.entry_identity(&walked).await?;
        let wanted = if index + 1 == depth {
            FileKind::File
        } else {
            FileKind::Directory
        };
        if identity.kind != wanted {
            return Err(match identity.kind {
                FileKind::SymLink => SkillResourceError::InvalidPath,
                _ => SkillResourceError::NotAFile,
            });
        }
    }
    Ok(path)
}

/// Reads a skill's resource, bounded by what may be held and what may be shown.
pub async fn read_skill_resource(
    files: &dyn FileSystem,
    directory: &Path,
    resource: &str,
    limit: Resolved,
    cancel: Option<&CancelToken>,
) -> Result<SkillResourceRead, SkillResourceError> {
    read_skill_resource_with_ceiling(files, directory, resource, limit, EMERGENCY_CEILING_BYTES, cancel).await
}

/// Reads a skill's resource against a stated emergency ceiling.
///
/// The ceiling is a parameter so a test can reach the "too large to look at"
/// path without writing sixty-four megabytes to disk.
pub async fn read_skill_resource_with_ceiling(
    files: &dyn FileSystem,
    directory: &Path,
    resource: &str,
    limit: Resolved,
    safety_ceiling: usize,
    cancel: Option<&CancelToken>,
) -> Result<SkillResourceRead, SkillResourceError> {
    let path = open_skill_resource(files, directory, resource).await?;
    let metadata = files.metadata(&path).await?;
    if !metadata.is_file {
        return Err(SkillResourceError::NotAFile);
    }
    let observed_bytes = usize::try_from(metadata.len).map_err(|_| SkillResourceError::TooLarge)?;

    let content_hash =
        validate_skill_resource_is_text(files, &path, observed_bytes.min(safety_ceiling), observed_bytes, cancel)
            .await?;

    let effective_limit = limit.effective_bytes();
    let read_len = observed_bytes.min(effective_limit.saturating_add(3).min(safety_ceiling));

    // Bounded reads give cancellation a chance between chunks instead of waiting
    // for the entire resource to finish loading.
    let mut window = Vec::with_capacity(read_len);
    while window.len() < read_len {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(SkillResourceError::Cancelled);
        }
        let offset = window.len();
        let wanted = READ_CHUNK_BYTES.min(read_len - offset);
        let chunk = files.read_range(&path, offset as u64, wanted).await?;
        let short = chunk.len() < wanted;
        window.extend(chunk);
        if short {
            break;
        }
    }

    let text = match str::from_utf8(&window) {
        Ok(text) => text,
        Err(error) => str::from_utf8(&window[..error.valid_up_to()]).map_err(|_| SkillResourceError::Binary)?,
    };

    Ok(SkillResourceRead {
        text: line_safe_prefix(text, effective_limit).to_owned(),
        observed_bytes,
        content_hash,
    })
}

/// Checks the skill's primary file still names what the catalog said.
pub async fn revalidate_primary_skill_identity(
    files: &dyn FileSystem,
    skill_file: &Path,
    expected_name: &str,
) -> Result<(), SkillResourceError> {
    let before = files.metadata(skill_file).await?;
    let length = before
        .len
        .min((MAX_FRONTMATTER_BYTES + 1) as u64)
        .try_into()
        .map_err(|_| SkillResourceError::TooLarge)?;
    let bytes = files.read_prefix(skill_file, length).await?;
    if bytes.len() != length {
        return Err(SkillResourceError::ResourceChanged);
    }
    let after = files.metadata(skill_file).await?;
    if before.len != after.len || before.modified != after.modified {
        return Err(SkillResourceError::ResourceChanged);
    }
    let file_name = skill_file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(SKILL_FILE_NAME);
    let SkillMetadataResult::Valid(metadata) = resolve_metadata(parse_skill_file(&bytes), file_name) else {
        return Err(SkillResourceError::ResourceChanged);
    };
    if metadata.name() != expected_name {
        return Err(SkillResourceError::ResourceChanged);
    }
    Ok(())
}

/// Whether the first `byte_count` bytes of a resource are text, and their
/// digest when those bytes are the whole resource.
///
/// The digest rides on the validation pass because that pass is the one that
/// already reads every byte; the later window is cut to the size limit, so a
/// digest of it would miss an edit past the limit.
///
/// A resource cut short by a ceiling may end in the middle of a character, and
/// that is not evidence of anything: the rest of the character is in the part
/// that was not read. Only enough of it is looked at to finish the character,
/// rather than reading on and finding a new one half-begun.
async fn validate_skill_resource_is_text(
    files: &dyn FileSystem,
    path: &Path,
    byte_count: usize,
    observed_bytes: usize,
    cancel: Option<&CancelToken>,
) -> Result<Option<ContentHash>, SkillResourceError> {
    let mut validator = IncrementalUtf8::default();
    let mut hasher = ContentHasher::new();
    let mut read_offset = 0usize;
    while read_offset < byte_count {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(SkillResourceError::Cancelled);
        }
        let wanted = VALIDATION_CHUNK_BYTES.min(byte_count - read_offset);
        let chunk = files.read_range(path, read_offset as u64, wanted).await?;
        if chunk.len() != wanted {
            return Err(SkillResourceError::Unreadable(FsError::Other {
                path: path.to_path_buf(),
                message: String::from("the resource ended before it said it would"),
            }));
        }
        validator.append(&chunk)?;
        hasher.update(&chunk);
        read_offset += chunk.len();
    }

    if !validator.pending.is_empty() && byte_count < observed_bytes {
        let sequence_len = utf8_sequence_len(validator.pending[0])?;
        let lookahead_len = (sequence_len - validator.pending.len()).min(observed_bytes - byte_count);
        let lookahead = files.read_range(path, byte_count as u64, lookahead_len).await?;
        if lookahead.len() != lookahead_len {
            return Err(SkillResourceError::Unreadable(FsError::Other {
                path: path.to_path_buf(),
                message: String::from("the resource ended before it said it would"),
            }));
        }
        validator.append(&lookahead)?;
    }
    validator.finish()?;
    Ok((byte_count == observed_bytes).then(|| hasher.finish()))
}

/// A UTF-8 check that survives being handed its input a window at a time.
#[derive(Debug, Default)]
struct IncrementalUtf8 {
    pending: Vec<u8>,
}

impl IncrementalUtf8 {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SkillResourceError> {
        let joined;
        let input = if self.pending.is_empty() {
            bytes
        } else {
            joined = [self.pending.as_slice(), bytes].concat();
            &joined
        };
        match str::from_utf8(input) {
            Ok(_) => {
                self.pending.clear();
                Ok(())
            }
            Err(error) if error.error_len().is_none() => {
                self.pending = input[error.valid_up_to()..].to_vec();
                Ok(())
            }
            Err(_) => Err(SkillResourceError::Binary),
        }
    }

    fn finish(&self) -> Result<(), SkillResourceError> {
        if self.pending.is_empty() {
            Ok(())
        } else {
            Err(SkillResourceError::Binary)
        }
    }
}

/// How many bytes the character starting with `first` occupies.
fn utf8_sequence_len(first: u8) -> Result<usize, SkillResourceError> {
    match first {
        0x00..=0x7F => Ok(1),
        0xC2..=0xDF => Ok(2),
        0xE0..=0xEF => Ok(3),
        0xF0..=0xF4 => Ok(4),
        _ => Err(SkillResourceError::Binary),
    }
}

#[cfg(test)]
mod tests;
