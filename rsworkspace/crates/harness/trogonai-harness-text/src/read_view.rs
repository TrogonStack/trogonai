//! What a file read shows a model once the bytes are in hand.
//!
//! Acquiring the bytes is a host's business and differs between hosts. What
//! the model is then shown must not differ, so the decision lives here and
//! every host calls it.

use trogonai_harness_types::ReadCoverage;

use crate::excerpt::{Excerpt, FileSnapshot, LineWindow, ReadLimits};

mod constants;
pub use constants::MAX_ATTACH_IMAGE_BYTES;

/// The bytes a read acquired and how the caller asked to see them.
#[derive(Debug, Clone, Copy)]
pub struct ReadSource<'a> {
    /// The path the model is told it read.
    pub path: &'a str,
    /// The prefix of the file that was read.
    pub bytes: &'a [u8],
    /// The length the host reported for the file, which may exceed `bytes`.
    pub file_len: u64,
    /// Whether `bytes` is the file from its first byte to its last.
    pub whole_file: bool,
    /// The lines asked for.
    pub window: LineWindow,
    /// Whether the call named no window at all.
    ///
    /// Only such a call attaches an image: a call that asked for lines asked
    /// for text.
    pub full_view: bool,
    /// The bounds on the rendered text.
    pub limits: ReadLimits,
    /// The largest image, in raw bytes, that may be attached.
    pub image_budget: usize,
}

/// What a read answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadView<'a> {
    /// The text body.
    pub body: String,
    /// How much of the file the body stands for.
    pub coverage: ReadCoverage,
    /// An image to attach, as its media type and raw bytes.
    pub image: Option<(&'static str, &'a [u8])>,
    /// The bytes a freshness digest is taken over, when the read reached the
    /// model at all.
    ///
    /// The digest is of the snapshot, not of the display: what a later
    /// overwrite has to know is whether the file still looks the way it did
    /// when it was read, and the window the model was shown says nothing about
    /// that. A file whose bytes were withheld records none, so an overwrite has
    /// nothing to claim was read.
    pub observed: Option<&'a [u8]>,
}

impl<'a> ReadView<'a> {
    /// Decides what `source` shows the model.
    #[must_use]
    pub fn of(source: ReadSource<'a>) -> Self {
        let snapshot_bytes = if source.whole_file {
            source.bytes
        } else {
            whole_characters(source.bytes)
        };
        let path = source.path;
        let file_len = source.file_len;

        if !crate::is_model_safe(snapshot_bytes) {
            if source.full_view
                && let Some(media_type) = image_media_type(snapshot_bytes)
                && source.whole_file
            {
                if snapshot_bytes.len() <= source.image_budget {
                    return Self {
                        body: format!(
                            "<path>{path}</path>\n<content>image attached ({media_type}, {file_len} bytes)</content>"
                        ),
                        coverage: ReadCoverage::FileShown,
                        image: Some((media_type, snapshot_bytes)),
                        observed: Some(snapshot_bytes),
                    };
                }
                let budget = source.image_budget;
                return Self {
                    body: format!(
                        "<path>{path}</path>\n<content>image not attached: {media_type} is {file_len} bytes, over the {budget}-byte attach limit</content>"
                    ),
                    coverage: ReadCoverage::Partial,
                    image: None,
                    observed: None,
                };
            }
            // The length the host reported rather than the length that was
            // read: a model told a 40 MB file was 10 MB would go looking for
            // the rest.
            return Self {
                body: omitted(path, file_len),
                coverage: ReadCoverage::Partial,
                image: None,
                observed: None,
            };
        }
        let contents = std::str::from_utf8(snapshot_bytes).expect("model-safe bytes are UTF-8");
        let snapshot = if source.whole_file {
            FileSnapshot::whole(contents)
        } else {
            FileSnapshot::capped(contents)
        };
        let excerpt = Excerpt::render(path, snapshot, source.window, source.limits);
        let coverage = excerpt.coverage();
        Self {
            body: excerpt.into_text(),
            coverage,
            image: None,
            observed: Some(snapshot_bytes),
        }
    }
}

/// The snapshot with a character the ceiling cut in half dropped.
///
/// The ceiling counts bytes and a character is several of them, so a snapshot
/// of a UTF-8 text file can end mid-sequence. Judged as it stands, that file is
/// not valid UTF-8 and the model is told it was binary, which is the one thing
/// the ceiling exists to avoid: it is there so a file too large to show whole
/// can still be read.
///
/// Only an unfinished sequence at the very end is dropped. Bytes that are
/// invalid rather than incomplete are left alone, because a file that really is
/// binary has to keep reading as binary.
fn whole_characters(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes,
        Err(error) if error.error_len().is_none() => &bytes[..error.valid_up_to()],
        Err(_) => bytes,
    }
}

/// The envelope a file gets when its bytes cannot go to a model as they are.
///
/// The size is named because it is the one fact about the file still worth
/// having: a model that asked for a 4 KB config and got a 40 MB binary knows it
/// asked for the wrong path.
fn omitted(path: &str, bytes: u64) -> String {
    format!("<path>{path}</path>\n<content>binary or non-utf8 file omitted ({bytes} bytes)</content>")
}

fn image_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
