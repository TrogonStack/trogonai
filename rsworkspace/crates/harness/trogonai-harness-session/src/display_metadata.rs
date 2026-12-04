//! What a session is called in a list, and where that name comes from.
//!
//! The sidecar is read through the private-state seam rather than a path, so
//! the name is resolved inside the session's own open directory and a link
//! planted in its place is refused rather than followed.

pub use crate::constants::DISPLAY_METADATA_MAX_SIDECAR_BYTES as MAX_SIDECAR_BYTES;
use crate::constants::DISPLAY_METADATA_SCHEMA_VERSION as SCHEMA_VERSION;
pub use crate::constants::DISPLAY_METADATA_SIDECAR_FILE as SIDECAR_FILE;
pub use crate::constants::IMAGE_TITLE;
use crate::constants::MAX_PREVIEW_BYTES;
use crate::constants::MAX_PREVIEW_LINES;
pub use crate::constants::MAX_TITLE_BYTES;
use crate::constants::MAX_TITLE_WORDS;
use serde_json::{Map, Value};

use trogonai_harness_host::{DurableError, HostFailureError, LeafName, PrivateStore};
use trogonai_harness_images::match_image_placeholder;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::HistoryTurn;

use crate::store_types::FALLBACK_TITLE;

/// The metadata was too large to write as a sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the display metadata is larger than a sidecar may hold")]
pub struct SidecarTooLargeError;

/// The former name of [`SidecarTooLargeError`].
pub type SidecarTooLarge = SidecarTooLargeError;

/// The bytes are not a sidecar the runtime can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the file is not session display metadata trogonai can read")]
pub struct InvalidSidecarError;

/// The former name of [`InvalidSidecarError`].
pub type InvalidSidecar = InvalidSidecarError;

/// Why a sidecar was not written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WriteSidecarError {
    /// There was more metadata than a sidecar may hold.
    #[error(transparent)]
    TooLarge(#[from] SidecarTooLargeError),
    /// The directory would not take the new contents.
    #[error(transparent)]
    Durable(#[from] DurableError),
}

/// What to show for a session in a list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DisplayMetadata {
    /// Nobody has written metadata for this session and none could be derived.
    #[default]
    Missing,
    /// The session has something to be called, and possibly more.
    Present {
        /// What to call it.
        title: String,
        /// The line of conversation shown under the title.
        preview: Option<String>,
        /// The project the session was first started in, when that was another.
        origin_workspace_root: Option<String>,
    },
}

impl DisplayMetadata {
    /// Whether anything is known about how to show this session.
    #[must_use]
    pub const fn is_present(&self) -> bool {
        matches!(self, Self::Present { .. })
    }

    pub(crate) fn has_usable_title(&self) -> bool {
        matches!(
            self,
            Self::Present { title, .. } if !title.trim().is_empty()
        )
    }

    /// What to call the session, falling back when nothing named it.
    #[must_use]
    pub fn title(&self) -> &str {
        match self {
            Self::Missing => FALLBACK_TITLE,
            Self::Present { title, .. } => title,
        }
    }

    /// The line shown under the title, when there is one.
    #[must_use]
    pub fn preview(&self) -> Option<&str> {
        match self {
            Self::Missing => None,
            Self::Present { preview, .. } => preview.as_deref(),
        }
    }

    /// The project the session was first started in, when that was another.
    #[must_use]
    pub fn origin_workspace_root(&self) -> Option<&str> {
        match self {
            Self::Missing => None,
            Self::Present {
                origin_workspace_root, ..
            } => origin_workspace_root.as_deref(),
        }
    }

    /// What the turns already stored say this session should be called.
    ///
    /// A session with no turns at all has nothing written for it yet. A session
    /// whose turns hold no prompt worth a title has been looked at and found to
    /// have none, which is a different answer, and the two are told apart so a
    /// later turn can still supply one.
    #[must_use]
    pub fn derive_from_history(history: &[HistoryTurn]) -> Self {
        let Some(candidate) = first_prompt_candidate(history) else {
            return Self::Missing;
        };

        match candidate {
            PromptCandidate::Text(prompt) => {
                let Some(first_line) = first_non_empty_line(prompt) else {
                    return Self::Missing;
                };
                let title = capped_title(first_line);
                Self::Present {
                    title,
                    preview: bounded_preview(prompt),
                    origin_workspace_root: None,
                }
            }
            PromptCandidate::ImageOnly => Self::Present {
                title: IMAGE_TITLE.to_owned(),
                preview: None,
                origin_workspace_root: None,
            },
        }
    }

    /// The sidecar bytes that say this.
    ///
    /// An absent metadata still writes the fallback title, because the sidecar
    /// records what to show and not whether anybody chose it.
    pub fn encode_sidecar(&self) -> Result<String, SidecarTooLargeError> {
        let mut object = Map::new();
        object.insert("schema_version".to_owned(), Value::from(SCHEMA_VERSION));
        object.insert("title".to_owned(), Value::from(self.title()));
        object.insert("preview".to_owned(), self.preview().map_or(Value::Null, Value::from));
        object.insert(
            "origin_workspace_root".to_owned(),
            self.origin_workspace_root().map_or(Value::Null, Value::from),
        );

        let encoded = Value::Object(object).to_string();
        if encoded.len() > MAX_SIDECAR_BYTES {
            return Err(SidecarTooLargeError);
        }
        Ok(encoded)
    }

    /// What a sidecar's bytes say, or why they say nothing readable.
    pub fn decode_sidecar(bytes: &[u8]) -> Result<Self, InvalidSidecarError> {
        if bytes.is_empty() || bytes.len() > MAX_SIDECAR_BYTES {
            return Err(InvalidSidecarError);
        }
        let parsed: Value = serde_json::from_slice(bytes).map_err(|_| InvalidSidecarError)?;
        let root = parsed.as_object().ok_or(InvalidSidecarError)?;
        if root.get("schema_version").and_then(Value::as_i64) != Some(SCHEMA_VERSION) {
            return Err(InvalidSidecarError);
        }

        let title = required_string(root.get("title"))?;
        if title.is_empty() {
            return Err(InvalidSidecarError);
        }

        Ok(Self::Present {
            title: title.to_owned(),
            preview: optional_string(root.get("preview"))?.map(str::to_owned),
            origin_workspace_root: optional_string(root.get("origin_workspace_root"))?.map(str::to_owned),
        })
    }

    /// What a sidecar's bytes say, treating an unreadable sidecar as none.
    ///
    /// A session nobody can read metadata for is still a session a person can
    /// resume, so a sidecar somebody corrupted must not take the listing down
    /// with it.
    #[must_use]
    pub fn decode_sidecar_or_fallback(bytes: &[u8]) -> Self {
        Self::decode_sidecar(bytes).unwrap_or(Self::Missing)
    }

    /// What the sidecar beside a session says, or nothing at all.
    ///
    /// A session whose sidecar is missing, unreadable, or not a regular file is
    /// still a session a person can resume, so none of those take the listing
    /// down with them. Only a host that cannot answer at all is reported, since
    /// that says nothing about this session in particular.
    ///
    /// # Errors
    ///
    /// Returns [`HostFailureError`] when the directory itself cannot be asked.
    pub async fn read_sidecar_or_fallback(session_dir: &PrivateStore) -> Result<Self, HostFailureError> {
        let file = match session_dir.handle().open_child_file(&sidecar_name()).await {
            Ok(Some(file)) => file,
            Ok(None) | Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
                return Ok(Self::Missing);
            }
            Err(failure) => return Err(failure),
        };
        Ok(match file.read_all(MAX_SIDECAR_BYTES).await {
            Ok(bytes) => Self::decode_sidecar_or_fallback(&bytes),
            Err(_) => Self::Missing,
        })
    }

    /// Writes the sidecar beside a session, all of it or none of it.
    ///
    /// # Errors
    ///
    /// Returns [`WriteSidecarError`] when the metadata does not fit a sidecar,
    /// or when the directory would not take it.
    pub async fn write_sidecar(&self, session_dir: &PrivateStore) -> Result<(), WriteSidecarError> {
        let bytes = self.encode_sidecar()?;
        session_dir
            .replace(&sidecar_name(), bytes.as_bytes())
            .await
            .map_err(WriteSidecarError::Durable)
    }
}

fn sidecar_name() -> LeafName {
    LeafName::new(SIDECAR_FILE).expect("the sidecar's own name is a name")
}

fn required_string(value: Option<&Value>) -> Result<&str, InvalidSidecarError> {
    value.ok_or(InvalidSidecarError)?.as_str().ok_or(InvalidSidecarError)
}

fn optional_string(value: Option<&Value>) -> Result<Option<&str>, InvalidSidecarError> {
    match value.ok_or(InvalidSidecarError)? {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(InvalidSidecarError),
    }
}

enum PromptCandidate<'history> {
    Text(&'history str),
    ImageOnly,
}

fn first_prompt_candidate(history: &[HistoryTurn]) -> Option<PromptCandidate<'_>> {
    history
        .iter()
        .find_map(|turn| turn.user().and_then(prompt_candidate_from_user))
}

fn prompt_candidate_from_user(user: &UserTurn) -> Option<PromptCandidate<'_>> {
    if is_canonical_image_only_text(&user.text, &user.images) {
        return Some(PromptCandidate::ImageOnly);
    }
    let trimmed = user.text.trim_matches([' ', '\t', '\r', '\n']);
    if !trimmed.is_empty() && !is_slash_command_only(trimmed) {
        return Some(PromptCandidate::Text(&user.text));
    }
    (!user.images.is_empty()).then_some(PromptCandidate::ImageOnly)
}

/// Whether `text` is exactly the canonical placeholders for `images`, in order.
///
/// A prompt that is only those placeholders is image-only syntax rather than a
/// title. Mixed prose around a placeholder stays text so the words are kept.
fn is_canonical_image_only_text(text: &str, images: &[ImageAttachment]) -> bool {
    if images.is_empty() {
        return false;
    }

    let bytes = text.as_bytes();
    let mut text_offset = 0usize;
    for (index, image) in images.iter().enumerate() {
        if index > 0 {
            if text_offset >= bytes.len() || bytes[text_offset] != b'\n' {
                return false;
            }
            text_offset += 1;
        }
        let Some(placeholder) = match_image_placeholder(text, text_offset) else {
            return false;
        };
        if placeholder.id != image.id {
            return false;
        }
        text_offset += placeholder.length;
    }
    text_offset == text.len()
}

fn is_slash_command_only(trimmed: &str) -> bool {
    trimmed.starts_with('/') && !trimmed.contains('\n')
}

fn first_non_empty_line(text: &str) -> Option<&str> {
    text.split('\n')
        .map(|line| line.trim_matches([' ', '\t', '\r']))
        .find(|line| !line.is_empty())
}

fn capped_title(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::new();
    let mut words: usize = 0;
    let mut index: usize = 0;

    while index < bytes.len() && words < MAX_TITLE_WORDS {
        while index < bytes.len() && is_ascii_space(bytes[index]) {
            index += 1;
        }
        let start = index;
        while index < bytes.len() && !is_ascii_space(bytes[index]) {
            index += 1;
        }
        if index == start {
            break;
        }

        let separator = usize::from(words > 0);
        let remaining = MAX_TITLE_BYTES - MAX_TITLE_BYTES.min(out.len() + separator);
        let word = &line[start..index];
        let take = trogonai_harness_text::boundary::backward_boundary(word, remaining);
        if take == 0 {
            break;
        }
        if words > 0 {
            out.push(' ');
        }
        out.push_str(&word[..take]);
        words += 1;
    }

    if out.is_empty() { FALLBACK_TITLE.to_owned() } else { out }
}

fn bounded_preview(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut line_count: usize = 0;

    for line in text.split('\n') {
        if line_count == MAX_PREVIEW_LINES {
            break;
        }
        let trimmed = line.trim_matches([' ', '\t', '\r']);
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let remaining = MAX_PREVIEW_BYTES - MAX_PREVIEW_BYTES.min(out.len());
        if remaining == 0 {
            break;
        }
        let take = trogonai_harness_text::boundary::backward_boundary(trimmed, remaining);
        out.push_str(&trimmed[..take]);
        line_count += 1;
        if take < trimmed.len() || out.len() >= MAX_PREVIEW_BYTES {
            break;
        }
    }

    (!out.is_empty()).then_some(out)
}

const fn is_ascii_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

#[cfg(test)]
#[path = "display_metadata_tests.rs"]
mod tests;
