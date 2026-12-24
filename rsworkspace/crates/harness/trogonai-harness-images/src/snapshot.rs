//! Checking an image's snapshot bytes, and handing a second owner its own copy
//! of them.

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use trogonai_harness_types::chat::ImageAttachment;

mod constants;
pub(crate) use constants::SNAPSHOT_DIGEST_HEX_LEN;

/// A snapshot could not be copied, so whatever needed the copy is abandoned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the image's snapshot could not be copied")]
pub struct SnapshotUnavailableError;

/// Copies an image's verified snapshot so a second owner has its own file.
///
/// Two owners cannot share one snapshot. The file is named after the image id
/// that owns it, and letting go of one owner would take the other's bytes with
/// it. The copy reads the source back and checks it against the digest that
/// was recorded with it, which is why it is allowed to refuse.
///
/// Here the copier arrives from whoever owns the turn, because the composer has no host under
/// it and compiles for `wasm32-unknown-unknown`.
pub trait SnapshotCopier {
    /// Copies `attachment`'s snapshot into a file the image `new_id` owns.
    ///
    /// # Errors
    ///
    /// [`SnapshotUnavailableError`] when the source cannot be read back and
    /// verified. Whatever asked for the copy is abandoned unchanged.
    fn copy(&self, attachment: &ImageAttachment, new_id: usize) -> Result<ImageAttachment, SnapshotUnavailableError>;
}

/// A copier for a turn that has no images to copy.
///
/// Refusing every call is the whole behavior: reaching it means something
/// carried an image where none was expected, and that is worth failing on
/// rather than papering over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoSnapshots;

impl SnapshotCopier for NoSnapshots {
    fn copy(&self, _attachment: &ImageAttachment, _new_id: usize) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }
}

/// Records an image's bytes where the runtime can find them again.
///
/// A session written before the runtime kept snapshots names images by the path they
/// were read from, which says nothing about what was there at the time. The
/// capturer copies the bytes somewhere the runtime owns and answers with the image that
/// now points at them.
///
/// Where it writes is the capturer's own business, for the same reason the
/// copier's directory is: this crate has no host under it and compiles for
/// `wasm32-unknown-unknown`.
///
/// The only real capturer writes through the file system, which is async, so
/// this trait is too.
#[async_trait(?Send)]
pub trait SnapshotCapturer {
    /// Records `attachment`'s bytes and answers with the image that points at
    /// them.
    ///
    /// # Errors
    ///
    /// [`SnapshotUnavailableError`] when the bytes cannot be read or written. The
    /// image is dropped from the conversation, because an image the runtime cannot show
    /// is worse than no image.
    async fn capture(&self, attachment: &ImageAttachment) -> Result<ImageAttachment, SnapshotUnavailableError>;
}

#[async_trait(?Send)]
impl SnapshotCapturer for NoSnapshots {
    async fn capture(&self, _attachment: &ImageAttachment) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }
}

/// Reads an image's snapshot back and checks it against what was recorded.
///
/// Here the loader arrives from whoever owns the turn, for the same reason the copier does: the
/// executor has no host under it and compiles for `wasm32-unknown-unknown`.
pub trait SnapshotLoader {
    /// Loads and verifies `attachment`'s snapshot.
    ///
    /// # Errors
    ///
    /// [`SnapshotUnreadableError`] naming the one thing that was wrong. Whatever
    /// asked for the bytes reports the image as unavailable and carries on with
    /// the rest.
    fn load(&self, attachment: &ImageAttachment) -> Result<VerifiedSnapshot, SnapshotUnreadableError>;
}

impl SnapshotLoader for NoSnapshots {
    fn load(&self, _attachment: &ImageAttachment) -> Result<VerifiedSnapshot, SnapshotUnreadableError> {
        Err(SnapshotUnreadableError::Unreadable)
    }
}

/// Why an image's snapshot could not be produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotUnreadableError {
    /// The snapshot file could not be opened or read.
    #[error("the snapshot file could not be read")]
    Unreadable,
    /// The snapshot path is not a plain file this image alone owns.
    #[error("the snapshot path is not a file this image alone owns")]
    PathUnsafe,
    /// The bytes were read and did not stand for the image.
    #[error(transparent)]
    Rejected(#[from] SnapshotRejectedError),
}

impl SnapshotUnreadableError {
    /// The name a trace records this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unreadable => "FileNotFound",
            Self::PathUnsafe => "ImageSnapshotPathUnsafe",
            Self::Rejected(rejected) => rejected.label(),
        }
    }
}

/// Why an image's snapshot bytes cannot stand for the image that recorded them.
///
/// Each answer names one thing that is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotRejectedError {
    /// The image never recorded a snapshot, so there is nothing to check
    /// against.
    #[error("the image recorded no snapshot")]
    NotRecorded,
    /// The recorded digest is not the length a sha256 is written with, so no
    /// bytes could ever match it.
    #[error("the recorded digest is not a sha256")]
    UnreadableDigest,
    /// The bytes are larger than the runtime will send.
    #[error("the snapshot is larger than trogonai will send")]
    TooLarge,
    /// The bytes hash to something other than what was recorded with them.
    #[error("the snapshot does not match the digest recorded with it")]
    Corrupt,
    /// The bytes do not open with any format the runtime knows how to send.
    #[error("the snapshot is not an image format trogonai can send")]
    UnsupportedFormat,
    /// The bytes are a real image, of a different format than the one the
    /// image recorded.
    #[error("the snapshot is a different format than the image recorded")]
    FormatMismatch,
}

impl SnapshotRejectedError {
    /// The name a trace records this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotRecorded => "MissingImageSnapshot",
            Self::UnreadableDigest => "InvalidImageSnapshotDigest",
            Self::TooLarge => "ImageTooLarge",
            Self::Corrupt => "ImageSnapshotCorrupt",
            Self::UnsupportedFormat => "UnsupportedImageType",
            Self::FormatMismatch => "ImageSnapshotMediaTypeMismatch",
        }
    }
}

/// Snapshot bytes that have been checked against everything the image recorded
/// about them.
///
/// Holding one is the proof: the bytes hash to the recorded digest, they fit
/// under [`MAX_IMAGE_BYTES`], and they open with the format the image claims.
/// Nothing hands a provider image bytes without one, which is why the fields
/// are private and the only way in is [`Self::verify`].
///
/// Reading is the half that needs a filesystem, so it stays with whoever has one; this is the
/// half that is the same everywhere, including under `wasm32`.
///
/// [`MAX_IMAGE_BYTES`]: crate::MAX_IMAGE_BYTES
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSnapshot {
    bytes: Vec<u8>,
    media_type: &'static str,
}

impl VerifiedSnapshot {
    /// Checks `bytes` against what `attachment` recorded about its snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotRejectedError`] naming the one thing that did not agree.
    pub fn verify(attachment: &ImageAttachment, bytes: Vec<u8>) -> Result<Self, SnapshotRejectedError> {
        let (Some(_), Some(expected)) = (&attachment.snapshot_path, &attachment.snapshot_sha256) else {
            return Err(SnapshotRejectedError::NotRecorded);
        };
        if expected.len() != SNAPSHOT_DIGEST_HEX_LEN {
            return Err(SnapshotRejectedError::UnreadableDigest);
        }
        if bytes.len() > crate::MAX_IMAGE_BYTES {
            return Err(SnapshotRejectedError::TooLarge);
        }
        if digest_hex(&bytes) != *expected {
            return Err(SnapshotRejectedError::Corrupt);
        }
        let detected = crate::detect_media_type_from_bytes(&bytes).ok_or(SnapshotRejectedError::UnsupportedFormat)?;
        if detected != attachment.media_type {
            return Err(SnapshotRejectedError::FormatMismatch);
        }
        Ok(Self {
            bytes,
            media_type: detected,
        })
    }

    /// The verified bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The format the bytes actually are.
    #[must_use]
    pub const fn media_type(&self) -> &'static str {
        self.media_type
    }

    /// Wraps bytes a host-owned admission step already derived from a
    /// verified snapshot, such as a downscaled copy that fits a provider's
    /// limits.
    ///
    /// There is no digest to check here: the derivation already started from
    /// a [`Self::verify`]d snapshot, and what it produced is a different byte
    /// string by construction, not a copy that could have moved underneath
    /// it. Re-checking it against the original attachment's digest would
    /// always fail.
    #[must_use]
    pub fn from_admitted(bytes: Vec<u8>, media_type: &'static str) -> Self {
        Self { bytes, media_type }
    }
}

/// The lowercase hex sha256 of `bytes`, spelled the way an attachment records
/// it.
fn digest_hex(bytes: &[u8]) -> String {
    trogonai_harness_types::hex::encode(&<Sha256 as Digest>::digest(bytes))
}

#[cfg(test)]
mod tests;

/// Lets go of a snapshot file nothing points at any more.
///
/// A snapshot outlives the turn that took it only for as long as something can
/// still be asked to show it. Once the last holder is gone the file is
/// litter, and the only actor that can remove it is one with a filesystem
/// under it, which this crate does not have.
pub trait SnapshotDiscarder {
    /// Removes the snapshot stored at `path`.
    ///
    /// Nothing can be done about a failure at this point: the conversation has
    /// already moved on, so a discarder reports nothing and the file is left
    /// where it is.
    fn discard(&self, path: &str);
}

impl SnapshotDiscarder for NoSnapshots {
    fn discard(&self, _path: &str) {}
}

/// Discards every snapshot among `candidates` that no image in `retained`
/// still points at.
///
/// Two images can name the same snapshot, so a path already visited is passed
/// over rather than discarded twice.
pub fn discard_unreferenced_snapshots(
    discarder: &dyn SnapshotDiscarder,
    candidates: &[ImageAttachment],
    retained: &[ImageAttachment],
) {
    let mut discarded: Vec<&str> = Vec::new();
    for candidate in candidates {
        let Some(path) = candidate.snapshot_path.as_deref() else {
            continue;
        };
        if discarded.contains(&path) {
            continue;
        }
        discarded.push(path);
        if retained
            .iter()
            .any(|attachment| attachment.snapshot_path.as_deref() == Some(path))
        {
            continue;
        }
        discarder.discard(path);
    }
}

#[cfg(test)]
mod discard_tests;
