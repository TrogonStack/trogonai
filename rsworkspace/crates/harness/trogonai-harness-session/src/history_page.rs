//! Reading a long conversation back a page at a time.
//!
//! A caller that wants the last hundred turns of a session does not want the
//! whole log replayed into memory. It asks for a page, and is handed back a
//! cursor to ask for the one before it.
//!
//! The store stays the authority. A cursor names the session, how long its
//! history was, when that revision was written, and a digest of every turn
//! before the page. If the session is written to in between, the digest no
//! longer matches and the cursor is refused rather than answered against
//! history that has moved underneath it. Refusing is the whole point: a page
//! numbered from the end of a growing list would silently skip or repeat turns.

use crate::constants::CONVERSATION_CURSOR_PREFIX;
use crate::constants::DIGEST_BYTES;
use crate::constants::DIGEST_DOMAIN;
use crate::constants::MAX_CURSOR_BYTES;
pub use crate::constants::MAX_HISTORY_PAGE_LIMIT;
use std::fmt;

use sha2::{Digest, Sha256};
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{SessionId, UnixMillis};

use crate::durable_state::DurableSessionState;
use crate::durable_turn::durable_turn_json;
use crate::log::{MarkerError, SessionOpenError};
use crate::read_boundary::ReadBoundaryError;
use crate::store_types::HistoryPage;
use crate::stored_session::SessionFormatError;

/// Why a page of history could not be handed over.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoadHistoryPageError {
    /// The name given does not name a session.
    #[error("that does not name a session")]
    InvalidSessionId,
    /// A page of no turns, or of more than may be read at once.
    #[error("that is not a number of turns a page may hold")]
    InvalidHistoryPageLimit,
    /// The cursor is not one this wrote.
    #[error("that is not a cursor into a session's history")]
    InvalidHistoryPageCursor,
    /// The cursor is one this wrote, about history that has since moved.
    #[error("the session was written to since that cursor was handed out")]
    StaleHistoryPageCursor,
    /// No session is stored under that name.
    #[error("no session is stored under that name")]
    SessionNotFound,
    /// The name does not lead to the plain directory it has to.
    #[error("a session entry is not the plain entry it should be")]
    SessionPathUnsafe,
    /// The session could not be reached.
    #[error("the session store could not be reached")]
    SessionStoreUnavailable,
    /// The session was written by a runtime that writes sessions this one does not
    /// read.
    #[error("the session was written in a format this trogonai does not read")]
    UnsupportedSessionFormat,
    /// What is stored is not a session.
    #[error("what is stored under that name is not a session")]
    CorruptSession,
}

impl From<ReadBoundaryError> for LoadHistoryPageError {
    fn from(error: ReadBoundaryError) -> Self {
        match error {
            ReadBoundaryError::Open(SessionOpenError::NotFound) => Self::SessionNotFound,
            ReadBoundaryError::Open(SessionOpenError::PathUnsafe)
            | ReadBoundaryError::Marker(MarkerError::PathUnsafe) => Self::SessionPathUnsafe,
            ReadBoundaryError::Marker(MarkerError::UnsupportedSchema) => Self::UnsupportedSessionFormat,
            ReadBoundaryError::Marker(MarkerError::InvalidFormat) => Self::CorruptSession,
            _ => Self::SessionStoreUnavailable,
        }
    }
}

/// Where in a session's history a page begins, and what stood before it.
///
/// This is handed to a caller as text and comes back as text, so it is a value
/// object with one spelling: [`parse`](Self::parse) refuses anything that does
/// not read back as exactly what [`Display`](fmt::Display) would have written.
/// Two spellings of one cursor would let two callers disagree about whether
/// they hold the same place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPageCursor {
    /// The session the page is from.
    pub session_id: SessionId,
    /// How many turns the session held when the cursor was handed out.
    pub history_len: usize,
    /// The revision it was handed out at.
    pub revision_ms: UnixMillis,
    /// A digest of every turn before the page.
    pub prefix_digest: [u8; DIGEST_BYTES],
    /// The turn the page begins at.
    pub start: usize,
}

impl HistoryPageCursor {
    /// Reads a cursor back from the text a caller was handed.
    ///
    /// # Errors
    ///
    /// Returns [`LoadHistoryPageError::InvalidHistoryPageCursor`] for anything
    /// that is not exactly what this writes, which includes a cursor whose
    /// fields are individually readable but whose text is spelled some other
    /// way.
    pub fn parse(raw: &str) -> Result<Self, LoadHistoryPageError> {
        let refused = || LoadHistoryPageError::InvalidHistoryPageCursor;
        if raw.is_empty() || raw.len() > MAX_CURSOR_BYTES {
            return Err(refused());
        }
        let mut fields = raw.split(':');
        if fields.next() != Some("v2") {
            return Err(refused());
        }
        let session_id = fields.next().ok_or_else(refused)?;
        let history_len: usize = fields.next().ok_or_else(refused)?.parse().map_err(|_| refused())?;
        let revision_ms: i64 = fields.next().ok_or_else(refused)?.parse().map_err(|_| refused())?;
        let digest_hex = fields.next().ok_or_else(refused)?;
        let start: usize = fields.next().ok_or_else(refused)?.parse().map_err(|_| refused())?;
        if fields.next().is_some() {
            return Err(refused());
        }
        if digest_hex.len() != DIGEST_BYTES * 2 || revision_ms < 0 || start > history_len {
            return Err(refused());
        }
        let session_id = SessionId::new(session_id).map_err(|_| refused())?;
        let mut prefix_digest = [0u8; DIGEST_BYTES];
        for (byte, pair) in prefix_digest.iter_mut().zip(digest_hex.as_bytes().as_chunks::<2>().0) {
            let text = std::str::from_utf8(pair).map_err(|_| refused())?;
            *byte = u8::from_str_radix(text, 16).map_err(|_| refused())?;
        }
        let cursor = Self {
            session_id,
            history_len,
            revision_ms: UnixMillis::new(revision_ms),
            prefix_digest,
            start,
        };
        if cursor.to_string() != raw {
            return Err(refused());
        }
        Ok(cursor)
    }
}

/// Where in a checkpoint-scoped history page a caller should begin.
///
/// It names only the session, how long the history was, and where the page starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationHistoryPageCursor {
    /// The session the page is from.
    pub session_id: SessionId,
    /// How many turns the session held when the cursor was handed out.
    pub history_len: usize,
    /// The turn the page begins at.
    pub start: usize,
}

impl ConversationHistoryPageCursor {
    /// Reads a checkpoint-scoped cursor back from the text a caller was handed.
    ///
    /// # Errors
    ///
    /// Returns [`LoadHistoryPageError::InvalidHistoryPageCursor`] for anything
    /// that is not exactly what this writes.
    pub fn parse(raw: &str) -> Result<Self, LoadHistoryPageError> {
        let refused = || LoadHistoryPageError::InvalidHistoryPageCursor;
        if raw.is_empty() || raw.len() > MAX_CURSOR_BYTES {
            return Err(refused());
        }
        let mut fields = raw.split(':');
        if fields.next() != Some(CONVERSATION_CURSOR_PREFIX) {
            return Err(refused());
        }
        let session_id = fields.next().ok_or_else(refused)?;
        let history_len: usize = fields.next().ok_or_else(refused)?.parse().map_err(|_| refused())?;
        let start: usize = fields.next().ok_or_else(refused)?.parse().map_err(|_| refused())?;
        if fields.next().is_some() || start > history_len {
            return Err(refused());
        }
        let session_id = SessionId::new(session_id).map_err(|_| refused())?;
        Ok(Self {
            session_id,
            history_len,
            start,
        })
    }
}

impl fmt::Display for ConversationHistoryPageCursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{CONVERSATION_CURSOR_PREFIX}:{}:{}:{}",
            self.session_id.as_str(),
            self.history_len,
            self.start
        )
    }
}

impl fmt::Display for HistoryPageCursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "v2:{}:{}:{}:",
            self.session_id.as_str(),
            self.history_len,
            self.revision_ms.as_millis()
        )?;
        for byte in self.prefix_digest {
            write!(formatter, "{byte:02x}")?;
        }
        write!(formatter, ":{}", self.start)
    }
}

/// Which turns a page holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryPageWindow {
    /// The first turn on the page.
    pub start: usize,
    /// One past the last turn on the page.
    pub end: usize,
}

/// The last `limit` turns before `exclusive_end`.
///
/// Pages are cut from the end backwards, because a conversation is read from
/// its most recent turn. A page shorter than `limit` is the first page there
/// is, not an error.
///
/// # Panics
///
/// Panics when `exclusive_end` is past the end of the history, which is a
/// caller that computed a window against a different session.
#[must_use]
pub fn select_history_page_window(history_len: usize, exclusive_end: usize, limit: usize) -> HistoryPageWindow {
    assert!(
        exclusive_end <= history_len,
        "a page cannot end past the history it is cut from"
    );
    HistoryPageWindow {
        start: exclusive_end.saturating_sub(limit),
        end: exclusive_end,
    }
}

/// Cuts one page out of a session's history.
///
/// Without a cursor the page is the last `limit` turns, and the cursor that
/// comes back reaches the ones before them. With a cursor the page is the
/// `limit` turns before where the cursor points, and the session has to still
/// be the one the cursor was cut from: the same id, at least as long, and with
/// the same turns standing before the page as when it was written.
///
/// The turns before the page are what is checked, rather than the whole
/// history, because turns added after the page was taken do not move it. Turns
/// added *before* it do, and that is exactly what the digest catches.
///
/// # Errors
///
/// [`LoadHistoryPageError::InvalidHistoryPageLimit`] for a page of no turns or
/// more than [`MAX_HISTORY_PAGE_LIMIT`],
/// [`LoadHistoryPageError::InvalidHistoryPageCursor`] for a cursor that is not
/// one or names another session, and
/// [`LoadHistoryPageError::StaleHistoryPageCursor`] for one whose session has
/// moved underneath it.
pub fn cut_history_page(
    state: &DurableSessionState,
    cursor: Option<&str>,
    limit: usize,
) -> Result<HistoryPage, LoadHistoryPageError> {
    if limit == 0 || limit > MAX_HISTORY_PAGE_LIMIT {
        return Err(LoadHistoryPageError::InvalidHistoryPageLimit);
    }
    let turns = state.history.turns();
    let anchor = match cursor {
        Some(raw) => {
            let held = HistoryPageCursor::parse(raw)?;
            if held.session_id != state.id {
                return Err(LoadHistoryPageError::InvalidHistoryPageCursor);
            }
            if held.history_len > turns.len() {
                return Err(LoadHistoryPageError::StaleHistoryPageCursor);
            }
            if held.prefix_digest
                != history_prefix_digest(&turns[..held.history_len])
                    .map_err(|_| LoadHistoryPageError::StaleHistoryPageCursor)?
            {
                return Err(LoadHistoryPageError::StaleHistoryPageCursor);
            }
            held
        }
        None => HistoryPageCursor {
            session_id: state.id.clone(),
            history_len: turns.len(),
            revision_ms: state.updated_at,
            prefix_digest: history_prefix_digest(turns).map_err(|_| LoadHistoryPageError::StaleHistoryPageCursor)?,
            start: turns.len(),
        },
    };

    let window = select_history_page_window(turns.len(), anchor.start, limit);
    let next_cursor = (window.start > 0).then(|| {
        HistoryPageCursor {
            start: window.start,
            ..anchor.clone()
        }
        .to_string()
    });
    Ok(HistoryPage {
        session_id: state.id.clone(),
        revision_ms: anchor.revision_ms,
        history_len: anchor.history_len,
        turns: turns[window.start..window.end].to_vec(),
        next_cursor,
    })
}

/// The index of the last compaction checkpoint in a history.
///
/// A checkpoint-scoped page uses this to decide where a conversation may be cut
/// without replaying the whole log.
#[must_use]
pub fn latest_checkpoint_history_index(turns: &[HistoryTurn]) -> usize {
    turns
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, turn)| matches!(turn, HistoryTurn::CompactedSummary(_)).then_some(index))
        .unwrap_or(0)
}

/// A digest of the turns that stand before a page.
///
/// Hashing a session's turns cannot come up short here, so this hands back the digest rather
/// than a result.
///
/// Each turn is hashed as the bytes it is written down as, followed by a NUL.
/// Canonical JSON never holds a literal NUL, so the run of turns cannot be read
/// two ways.
/// Returns [`SessionFormatError::Malformed`] when a turn carries review feedback
/// that could not have come from a host review hold.
pub fn history_prefix_digest(turns: &[HistoryTurn]) -> Result<[u8; DIGEST_BYTES], SessionFormatError> {
    for turn in turns {
        if let HistoryTurn::Assistant(assistant) = turn {
            for step in &assistant.execution.tool_steps {
                for result in &step.tool_results {
                    crate::durable_turn::validate_review_feedback(result)?;
                }
            }
        }
    }
    let mut hasher = Sha256::new();
    hasher.update(DIGEST_DOMAIN.as_bytes());
    for turn in turns {
        hasher.update(durable_turn_json(turn).to_string().as_bytes());
        hasher.update([0u8]);
    }
    Ok(hasher.finalize().into())
}

#[cfg(test)]
#[path = "history_page_tests.rs"]
mod tests;
