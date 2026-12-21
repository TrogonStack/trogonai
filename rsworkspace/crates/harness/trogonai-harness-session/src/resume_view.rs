//! The picture of a session the runtime paints before it has finished reading one.
//!
//! The cached text is repainted into a terminal without being re-escaped, so it
//! is checked on the way in and again on the way out: printable text, newlines,
//! and a closed list of colour and weight sequences. Anything else, including
//! anything that could move the cursor or clear the screen, means the cache is
//! not used.

use crate::constants::FIXED_HEADER_BYTES;
pub use crate::constants::MAX_TEXT_BYTES;
use crate::constants::RESUME_VIEW_CONVERSATION_TAG as CONVERSATION_TAG;
use crate::constants::RESUME_VIEW_MAGIC as MAGIC;
use crate::constants::RESUME_VIEW_MAX_SIDECAR_BYTES as MAX_SIDECAR_BYTES;
use crate::constants::RESUME_VIEW_SCHEMA_VERSION as SCHEMA_VERSION;
pub use crate::constants::RESUME_VIEW_SIDECAR_FILE as SIDECAR_FILE;
use std::num::{NonZeroU16, NonZeroU64};

use trogonai_harness_host::{DurableError, HostFailureError, LeafName, PrivateStore};
use trogonai_harness_types::SessionId;

use crate::event_log::EventIdentifier;

/// Bounded rendered text that the cached screen can safely repaint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedText {
    text: String,
    complete: bool,
}

impl RenderedText {
    /// Retains visible text and supported styling while removing live hyperlinks.
    ///
    /// # Errors
    ///
    /// Rejects unsupported or unterminated terminal controls and empty captures.
    pub fn capture(source: &str) -> Result<Self, ResumeViewError> {
        let mut text = String::with_capacity(source.len().min(MAX_TEXT_BYTES));
        let mut cursor = 0;
        while cursor < source.len() {
            let remaining = &source[cursor..];
            let bytes = remaining.as_bytes();
            let length = if bytes[0] == 0x1b {
                if remaining.starts_with("\x1b]8;") {
                    let end = trogonai_harness_text::width::ansi_sequence_end(source, cursor);
                    let sequence = &source[cursor..end];
                    if !sequence.ends_with('\x07') && !sequence.ends_with("\x1b\\") {
                        return Err(ResumeViewError::Invalid);
                    }
                    cursor = end;
                    continue;
                }
                sgr_sequence_len(bytes).ok_or(ResumeViewError::Invalid)?
            } else {
                if (bytes[0] < b' ' && bytes[0] != b'\n') || bytes[0] == 0x7f {
                    return Err(ResumeViewError::Invalid);
                }
                remaining.chars().next().ok_or(ResumeViewError::Invalid)?.len_utf8()
            };
            if text.len() + length > MAX_TEXT_BYTES {
                break;
            }
            text.push_str(&remaining[..length]);
            cursor += length;
        }
        if !is_visible_text(&text) {
            return Err(ResumeViewError::Invalid);
        }
        Ok(Self {
            text,
            complete: cursor == source.len(),
        })
    }

    /// Whether every visible source unit fit in the cached view.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }

    /// Releases the validated text for the sidecar writer.
    #[must_use]
    pub fn into_text(self) -> String {
        self.text
    }
}

/// The cached screen is not one the runtime can store or trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResumeViewError {
    /// The bytes are not a resume view, or hold text that must not be repainted.
    #[error("the cached screen is not one trogonai can repaint")]
    Invalid,
    /// There is more cached text than a sidecar may hold.
    #[error("the cached screen holds more text than one may")]
    TooLarge,
}

/// Which run of the event log a boundary belongs to.
///
/// Two sessions can be at the same sequence number in different runs of the
/// log, so a cache is only current if it names the same run. It is the same
/// thing the log itself names a run by, under the name this reads better as.
pub type LogGeneration = EventIdentifier;

/// How far through the event log a cached screen was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Boundary {
    /// The run of the log the sequence number counts within.
    pub log_generation: LogGeneration,
    /// The last event the screen shows.
    pub seq: u64,
    /// How large the log was when the screen was taken.
    pub event_log_bytes: u64,
}

impl Boundary {
    /// Where a conversation log stands, as a cached screen names it.
    ///
    /// A conversation log carries no run identifier of its own. It is written
    /// whole only after a fresh publication instance has been reserved, the
    /// instances only climb, and between rewrites the log only grows, so the
    /// instance and the log's length name one place in one log. Frames are not
    /// counted here: the length already says how far the log reaches.
    #[must_use]
    pub fn conversation(publication_instance: NonZeroU64, log_bytes: u64) -> Self {
        let mut generation = [0; LogGeneration::BYTES];
        let (instance, tag) = generation.split_at_mut(8);
        instance.copy_from_slice(&publication_instance.get().to_le_bytes());
        tag.copy_from_slice(CONVERSATION_TAG);
        Self {
            log_generation: LogGeneration::from_bytes(generation),
            seq: 0,
            event_log_bytes: log_bytes,
        }
    }
}

/// The terminal a cached screen was painted for.
///
/// The dimensions cannot be zero, because a screen with no rows is not a screen that was
/// painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capture {
    /// Rows the terminal had.
    pub terminal_rows: NonZeroU16,
    /// Columns the terminal had.
    pub terminal_cols: NonZeroU16,
    /// Whether the screen was finished being painted.
    pub complete: bool,
}

impl Capture {
    /// Whether this screen can be repainted into a terminal of this size.
    ///
    /// A half-painted screen is never repainted, and neither is one taken at
    /// another size, because the text holds no line breaks a reflow could use.
    #[must_use]
    pub fn can_paint_at(&self, terminal_rows: u16, terminal_cols: u16) -> bool {
        self.complete && self.terminal_rows.get() == terminal_rows && self.terminal_cols.get() == terminal_cols
    }
}

/// A cached screen and what it is a screen of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// The session it was taken from.
    pub session_id: SessionId,
    /// How far through that session's log it was taken.
    pub boundary: Boundary,
    /// The terminal it was painted for.
    pub capture: Capture,
    /// The text to repaint.
    pub text: String,
}

/// What a cached screen turned out to be worth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    /// No screen was cached.
    Missing,
    /// A screen was cached but cannot be read.
    Invalid,
    /// A screen was cached for some other session or some other place in the log.
    Stale,
    /// A screen taken at exactly the place being resumed from.
    Exact(View),
    /// A screen taken earlier in the same log, still worth showing first.
    Older(View),
}

/// Why a cached screen was not written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WriteViewError {
    /// The screen is not one the runtime can store.
    #[error(transparent)]
    Unstorable(#[from] ResumeViewError),
    /// The directory would not take the new contents.
    #[error(transparent)]
    Durable(#[from] DurableError),
    /// The log has nothing a cached screen could later be matched against, or
    /// this run can no longer say where it stands.
    #[error("the session log has no place a cached screen could be matched against")]
    Unanchored,
}

/// The cached screen beside a session, if it is still worth showing.
///
/// Every way of failing to read one is the same answer to the caller: paint
/// nothing and wait for the log. Only the absence of a sidecar is told apart
/// from a sidecar that cannot be trusted, because the first is what a session
/// nobody has resumed yet looks like.
pub async fn load_matching(session_dir: &PrivateStore, session_id: &SessionId, boundary: &Boundary) -> LoadOutcome {
    let file = match session_dir.handle().open_child_file(&sidecar_name()).await {
        Ok(Some(file)) => file,
        Ok(None) | Err(HostFailureError::NotFound) => return LoadOutcome::Missing,
        Err(_) => return LoadOutcome::Invalid,
    };
    let Ok(stat) = file.stat().await else {
        return LoadOutcome::Invalid;
    };
    if !stat.is_private_file() {
        return LoadOutcome::Invalid;
    }
    let Ok(bytes) = file.read_all(MAX_SIDECAR_BYTES).await else {
        return LoadOutcome::Invalid;
    };
    let Ok(view) = View::decode(&bytes) else {
        return LoadOutcome::Invalid;
    };
    view.classify(session_id, boundary)
}

fn sidecar_name() -> LeafName {
    crate::own_names::fixed_leaf(SIDECAR_FILE)
}

impl View {
    /// Caches this screen beside its session, all of it or none of it.
    ///
    /// # Errors
    ///
    /// Returns [`WriteViewError`] when the screen is not one the runtime would repaint,
    /// or when the directory would not take it.
    pub async fn write(&self, session_dir: &PrivateStore) -> Result<(), WriteViewError> {
        let encoded = self.encode()?;
        session_dir
            .replace(&sidecar_name(), &encoded)
            .await
            .map_err(WriteViewError::Durable)
    }

    /// The sidecar bytes that hold this screen.
    pub fn encode(&self) -> Result<Vec<u8>, ResumeViewError> {
        if self.text.len() > MAX_TEXT_BYTES {
            return Err(ResumeViewError::TooLarge);
        }
        if !is_visible_text(&self.text) {
            return Err(ResumeViewError::Invalid);
        }

        let session_id = self.session_id.as_str().as_bytes();
        let session_id_len = u16::try_from(session_id.len()).map_err(|_| ResumeViewError::Invalid)?;
        let text_len = u32::try_from(self.text.len()).map_err(|_| ResumeViewError::TooLarge)?;

        let mut out = Vec::with_capacity(FIXED_HEADER_BYTES + session_id.len() + self.text.len());
        out.extend_from_slice(MAGIC);
        out.push(SCHEMA_VERSION);
        out.extend_from_slice(&session_id_len.to_le_bytes());
        out.extend_from_slice(&self.capture.terminal_rows.get().to_le_bytes());
        out.extend_from_slice(&self.capture.terminal_cols.get().to_le_bytes());
        out.push(u8::from(self.capture.complete));
        out.extend_from_slice(self.boundary.log_generation.as_bytes());
        out.extend_from_slice(&self.boundary.seq.to_le_bytes());
        out.extend_from_slice(&self.boundary.event_log_bytes.to_le_bytes());
        out.extend_from_slice(&text_len.to_le_bytes());
        out.extend_from_slice(session_id);
        out.extend_from_slice(self.text.as_bytes());
        Ok(out)
    }

    /// The screen a sidecar's bytes hold, or why they hold none.
    pub fn decode(bytes: &[u8]) -> Result<Self, ResumeViewError> {
        if bytes.len() < FIXED_HEADER_BYTES || bytes.len() > MAX_SIDECAR_BYTES {
            return Err(ResumeViewError::Invalid);
        }

        let mut cursor = Cursor::new(bytes);
        if cursor.take(MAGIC.len())? != MAGIC || cursor.take(1)?[0] != SCHEMA_VERSION {
            return Err(ResumeViewError::Invalid);
        }
        let session_id_len = cursor.read_u16()?;
        let terminal_rows = cursor.read_u16()?;
        let terminal_cols = cursor.read_u16()?;
        let complete = cursor.take(1)?[0];
        let generation: [u8; LogGeneration::BYTES] = cursor.take_array()?;
        let seq = cursor.read_u64()?;
        let event_log_bytes = cursor.read_u64()?;
        let text_len = usize::try_from(cursor.read_u32()?).map_err(|_| ResumeViewError::Invalid)?;

        let (Some(terminal_rows), Some(terminal_cols)) =
            (NonZeroU16::new(terminal_rows), NonZeroU16::new(terminal_cols))
        else {
            return Err(ResumeViewError::Invalid);
        };
        if session_id_len == 0 || complete > 1 || text_len > MAX_TEXT_BYTES {
            return Err(ResumeViewError::Invalid);
        }

        let session_id = cursor.take(usize::from(session_id_len))?;
        let text = cursor.take(text_len)?;
        if !cursor.is_done() {
            return Err(ResumeViewError::Invalid);
        }

        let text = std::str::from_utf8(text).map_err(|_| ResumeViewError::Invalid)?;
        if !is_visible_text(text) {
            return Err(ResumeViewError::Invalid);
        }
        let session_id = std::str::from_utf8(session_id)
            .ok()
            .and_then(|raw| SessionId::new(raw).ok())
            .ok_or(ResumeViewError::Invalid)?;

        Ok(Self {
            session_id,
            boundary: Boundary {
                log_generation: LogGeneration::from_bytes(generation),
                seq,
                event_log_bytes,
            },
            capture: Capture {
                terminal_rows,
                terminal_cols,
                complete: complete == 1,
            },
            text: text.to_owned(),
        })
    }

    /// What this cached screen is worth to somebody resuming at `boundary`.
    ///
    /// A screen from another session or another run of the log is stale, and so
    /// is one taken further on than the place being resumed from: the log only
    /// grows, so a cache ahead of it was written by something that has since
    /// been rolled back.
    #[must_use]
    pub fn classify(self, session_id: &SessionId, boundary: &Boundary) -> LoadOutcome {
        if &self.session_id != session_id
            || self.boundary.log_generation != boundary.log_generation
            || self.boundary.seq > boundary.seq
            || self.boundary.event_log_bytes > boundary.event_log_bytes
        {
            return LoadOutcome::Stale;
        }
        if self.boundary == *boundary {
            LoadOutcome::Exact(self)
        } else {
            LoadOutcome::Older(self)
        }
    }
}

/// Whether this text can be written straight to a terminal.
///
/// Printable characters and newlines, plus the colour and weight sequences
/// listed in [`sgr_sequence_len`]. Text that is only newlines shows nothing, so
/// it is not a screen worth caching.
fn is_visible_text(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }

    let bytes = text.as_bytes();
    let mut has_content = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == 0x1b {
            let Some(length) = sgr_sequence_len(&bytes[index..]) else {
                return false;
            };
            index += length;
            continue;
        }
        if (byte < b' ' && byte != b'\n') || byte == 0x7f {
            return false;
        }
        if byte != b'\n' {
            has_content = true;
        }
        index += 1;
    }
    has_content
}

/// The length of the escape sequence at the front of `text`, if it is one of
/// the sequences a cached screen may hold.
///
/// A closed list rather than a parser: the reset, four weights, inverse and
/// strike-through, the sixteen basic colours and their bright forms as
/// foreground or background, and the 256-colour and true-colour forms of both.
/// Nothing that moves the cursor, clears anything, or opens a hyperlink.
fn sgr_sequence_len(text: &[u8]) -> Option<usize> {
    if text.len() < 4 || text[0] != 0x1b || text[1] != b'[' {
        return None;
    }
    let end = text[2..].iter().position(|byte| *byte == b'm')?;

    let mut values = [0_u16; 5];
    let mut count = 0;
    for part in text[2..end + 2].split(|byte| *byte == b';') {
        if part.is_empty() || count == values.len() {
            return None;
        }
        values[count] = std::str::from_utf8(part).ok()?.parse().ok()?;
        count += 1;
    }

    let safe = match count {
        1 => matches!(
            values[0],
            0..=4 | 7 | 9 | 30..=37 | 40..=47 | 90..=97 | 100..=107
        ),
        3 => matches!(values[0], 38 | 48) && values[1] == 5 && values[2] <= 255,
        5 => matches!(values[0], 38 | 48) && values[1] == 2 && values[2] <= 255 && values[3] <= 255 && values[4] <= 255,
        _ => false,
    };
    safe.then_some(end + 3)
}

struct Cursor<'bytes> {
    bytes: &'bytes [u8],
    offset: usize,
}

impl<'bytes> Cursor<'bytes> {
    const fn new(bytes: &'bytes [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, length: usize) -> Result<&'bytes [u8], ResumeViewError> {
        let end = self.offset.checked_add(length).ok_or(ResumeViewError::Invalid)?;
        let taken = self.bytes.get(self.offset..end).ok_or(ResumeViewError::Invalid)?;
        self.offset = end;
        Ok(taken)
    }

    fn take_array<const N: usize>(&mut self) -> Result<[u8; N], ResumeViewError> {
        let rest = self.bytes.get(self.offset..).ok_or(ResumeViewError::Invalid)?;
        let taken = *rest.first_chunk::<N>().ok_or(ResumeViewError::Invalid)?;
        self.offset += N;
        Ok(taken)
    }

    fn read_u16(&mut self) -> Result<u16, ResumeViewError> {
        Ok(u16::from_le_bytes(self.take_array()?))
    }

    fn read_u32(&mut self) -> Result<u32, ResumeViewError> {
        Ok(u32::from_le_bytes(self.take_array()?))
    }

    fn read_u64(&mut self) -> Result<u64, ResumeViewError> {
        Ok(u64::from_le_bytes(self.take_array()?))
    }

    const fn is_done(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

#[cfg(test)]
#[path = "resume_view_tests.rs"]
mod tests;
