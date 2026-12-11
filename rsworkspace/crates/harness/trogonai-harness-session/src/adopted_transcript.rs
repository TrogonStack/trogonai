//! The transcript a model call was last sent in place of the assembled one.
//!
//! A hook that edits what the model sees leaves no trace in the turns the
//! session commits: the turns stay what the user and the tools said. Only the
//! request the provider accepted says what the model was actually shown, so
//! that request is stored beside the session and this record pins it by digest.
//! A reload re-applies the latest one, plus everything journaled after it,
//! instead of trusting whatever file or memory held the edit.

use std::num::NonZeroU64;

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_types::ContentHash;

use crate::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use crate::constants::{
    ADOPTED_TRANSCRIPT_HANDLE_MAX_BYTES, ADOPTED_TRANSCRIPT_HANDLE_PREFIX, ADOPTED_TRANSCRIPT_HANDLE_SUFFIX,
    MAX_RESULT_FRAME_BYTES,
};

/// One accepted replacement: where its content is stored, how large it is,
/// the digest that pins it, and how many replies of the session it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedTranscriptRecord {
    handle: String,
    bytes: u64,
    sha256: ContentHash,
    replies: NonZeroU64,
}

/// A handle that could not name stored content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("an adopted transcript handle is not one")]
pub struct InvalidAdoptedTranscriptHandleError;

#[derive(Serialize)]
struct AdoptedTranscriptJson<'a> {
    handle: &'a str,
    bytes: u64,
    sha256: String,
    replies: u64,
}

impl AdoptedTranscriptRecord {
    /// A record of content stored under `handle`, `bytes` long with digest
    /// `sha256`, that covers the session's first `replies` replies.
    ///
    /// # Errors
    /// Returns [`InvalidAdoptedTranscriptHandleError`] for a handle that is
    /// empty, longer than a stored name may be, walks upward, or carries a
    /// character a stored name may not.
    pub fn new(
        handle: impl Into<String>,
        bytes: u64,
        sha256: ContentHash,
        replies: NonZeroU64,
    ) -> Result<Self, InvalidAdoptedTranscriptHandleError> {
        let handle = handle.into();
        if !names_stored_content(&handle) {
            return Err(InvalidAdoptedTranscriptHandleError);
        }
        Ok(Self {
            handle,
            bytes,
            sha256,
            replies,
        })
    }

    /// The name the content is stored under.
    #[must_use]
    pub fn handle(&self) -> &str {
        &self.handle
    }

    /// How large the content is.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The digest the content must have.
    #[must_use]
    pub fn sha256(&self) -> &ContentHash {
        &self.sha256
    }

    /// How many of the session's replies the transcript ends with: the last
    /// message it holds is that reply.
    #[must_use]
    pub fn replies(&self) -> NonZeroU64 {
        self.replies
    }

    /// Whether `content` is exactly what this record pins.
    #[must_use]
    pub fn pins(&self, content: &[u8]) -> bool {
        u64::try_from(content.len()).is_ok_and(|len| len == self.bytes) && ContentHash::of(content) == self.sha256
    }

    pub(crate) fn json(&self) -> Value {
        crate::plain_json::plain_value(&AdoptedTranscriptJson {
            handle: &self.handle,
            bytes: self.bytes,
            sha256: self.sha256.to_string(),
            replies: self.replies.get(),
        })
    }

    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        if object.len() != 4 {
            return None;
        }
        let handle = object.get("handle")?.as_str()?;
        let bytes = object.get("bytes")?.as_u64()?;
        let sha256 = ContentHash::parse(object.get("sha256")?.as_str()?)?;
        let replies = NonZeroU64::new(object.get("replies")?.as_u64()?)?;
        Self::new(handle, bytes, sha256, replies).ok()
    }
}

fn names_stored_content(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= ADOPTED_TRANSCRIPT_HANDLE_MAX_BYTES
        && !handle.contains("..")
        && handle
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// The transcript a session last adopted, if any.
///
/// The latest adoption wins: each one already carries everything the model was
/// shown up to its reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdoptedTranscriptState {
    record: Option<AdoptedTranscriptRecord>,
}

impl AdoptedTranscriptState {
    /// Adopts `next`, or leaves an identical repeat unchanged.
    ///
    /// Returns whether the state changed.
    pub fn record(&mut self, next: AdoptedTranscriptRecord) -> bool {
        if self.record.as_ref() == Some(&next) {
            return false;
        }
        self.record = Some(next);
        true
    }

    /// The transcript adopted last, if any.
    #[must_use]
    pub fn current(&self) -> Option<&AdoptedTranscriptRecord> {
        self.record.as_ref()
    }

    /// Whether the session never adopted a transcript.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.record.is_none()
    }

    /// Whether a replacement state keeps the adoption `previous` recorded.
    ///
    /// Compaction and archive rewrites replace a state wholesale; none of them
    /// may forget or swap the transcript the model was last shown. Only a new
    /// adoption changes it.
    pub(crate) fn retains(&self, previous: &Self) -> bool {
        previous.record.is_none() || self.record == previous.record
    }

    pub(crate) fn json(&self) -> Value {
        self.record.as_ref().map_or(Value::Null, AdoptedTranscriptRecord::json)
    }

    pub(crate) fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            record: Some(AdoptedTranscriptRecord::parse(value)?),
        })
    }
}

/// Why an adopted transcript's content could not be stored or read back.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdoptedTranscriptContentError {
    /// The content is larger than stored content may be.
    #[error("the transcript is {0} bytes, more than a stored transcript may hold")]
    TooLarge(usize),
    /// The store refused the write or the read.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
    /// The content's name is not one a record may carry.
    #[error(transparent)]
    Handle(#[from] InvalidAdoptedTranscriptHandleError),
    /// What is stored is not what the record pins.
    #[error("the stored transcript is not the one the session recorded")]
    Unpinned,
}

/// Stores `content` beside the session, named after its digest, and gives the
/// record that adopts it as ending with the session's `replies`-th reply.
///
/// Writing the record to the log is the caller's, so the content is in place
/// before anything points at it.
///
/// # Errors
/// Returns [`AdoptedTranscriptContentError`] when the content is too large to
/// store or the store refuses it.
pub async fn store_adopted_transcript(
    capability: &mut SessionChildCapability,
    content: &[u8],
    replies: NonZeroU64,
) -> Result<AdoptedTranscriptRecord, AdoptedTranscriptContentError> {
    if content.len() > MAX_RESULT_FRAME_BYTES {
        return Err(AdoptedTranscriptContentError::TooLarge(content.len()));
    }
    let bytes = u64::try_from(content.len()).map_err(|_| AdoptedTranscriptContentError::TooLarge(content.len()))?;
    let sha256 = ContentHash::of(content);
    let handle = format!("{ADOPTED_TRANSCRIPT_HANDLE_PREFIX}{sha256}{ADOPTED_TRANSCRIPT_HANDLE_SUFFIX}");
    let name = ManagedName::new(handle.as_str())?;
    capability
        .atomic_replace(ManagedChildKind::ToolResults, &name, content)
        .await?;
    Ok(AdoptedTranscriptRecord::new(handle, bytes, sha256, replies)?)
}

/// The content `record` pins, read back from beside the session.
///
/// # Errors
/// Returns [`AdoptedTranscriptContentError`] when the content cannot be read
/// or is not exactly what the record pins.
pub async fn load_adopted_transcript(
    capability: &mut SessionChildCapability,
    record: &AdoptedTranscriptRecord,
) -> Result<Vec<u8>, AdoptedTranscriptContentError> {
    let name = ManagedName::new(record.handle())?;
    let file = capability
        .open_file_read_only(ManagedChildKind::ToolResults, &name)
        .await?;
    let content = file.read_to_end(MAX_RESULT_FRAME_BYTES).await?;
    if !record.pins(&content) {
        return Err(AdoptedTranscriptContentError::Unpinned);
    }
    Ok(content)
}

impl serde::Serialize for AdoptedTranscriptRecord {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.json().serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for AdoptedTranscriptRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom("invalid adopted transcript record"))
    }
}

#[cfg(test)]
#[path = "adopted_transcript_tests.rs"]
mod tests;
