//! What every journal record carries, so one read of the last record is the
//! whole head.

use std::num::NonZeroU64;

use async_nats::HeaderMap;
use trogonai_harness_host::journal::{JournalCursor, JournalEpoch, JournalSequence, JournalStoreError};
use trogonai_harness_types::hash::ContentHash;

use crate::constants::{AUTHORITY_HEADER, EPOCH_HEADER, RETRY_HEADER, SEQUENCE_HEADER};

/// The most recent append, kept on every later record so an exact retry is
/// recognised after a checkpoint or another record has landed on top of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Retry {
    pub(crate) expected: JournalCursor,
    pub(crate) digest: ContentHash,
}

/// Where a journal's current worker authority is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthorityAt {
    /// No claim or scope change has been recorded.
    None,
    /// The head record is the authority record.
    Head,
    /// The authority record at this stream sequence.
    Sequence(u64),
}

/// A journal's state as its last record states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Head {
    /// The stream sequence of the last record, or zero for no record. Every
    /// write is guarded on it, so any record landing in between refuses it.
    pub(crate) guard: u64,
    pub(crate) cursor: JournalCursor,
    pub(crate) retry: Option<Retry>,
    pub(crate) authority: AuthorityAt,
}

impl Head {
    pub(crate) fn empty() -> Self {
        Self {
            guard: 0,
            cursor: JournalCursor::INITIAL,
            retry: None,
            authority: AuthorityAt::None,
        }
    }

    /// The head an authority or other record states. An authority record is
    /// its own authority; any other names the current one.
    pub(crate) fn from_record(guard: u64, is_authority: bool, headers: &HeaderMap) -> Result<Self, JournalStoreError> {
        let cursor = cursor(headers)?;
        let retry = headers
            .get(RETRY_HEADER)
            .map(|value| parse_retry(value.as_str()))
            .transpose()?;
        let authority = if is_authority {
            AuthorityAt::Head
        } else {
            match headers.get(AUTHORITY_HEADER) {
                Some(value) => {
                    AuthorityAt::Sequence(value.as_str().parse().map_err(|_| JournalStoreError::Unavailable)?)
                }
                None => AuthorityAt::None,
            }
        };
        Ok(Self {
            guard,
            cursor,
            retry,
            authority,
        })
    }

    /// The authority a record written on top of this head must name.
    pub(crate) fn authority_sequence(&self) -> Option<u64> {
        match self.authority {
            AuthorityAt::None => None,
            AuthorityAt::Head => Some(self.guard),
            AuthorityAt::Sequence(sequence) => Some(sequence),
        }
    }
}

/// The cursor a record leaves durable.
pub(crate) fn cursor(headers: &HeaderMap) -> Result<JournalCursor, JournalStoreError> {
    let number = |name| headers.get(name).map(|value| value.as_str());
    parse_cursor(number(EPOCH_HEADER), number(SEQUENCE_HEADER))
}

/// The cursor these decimal epoch and sequence numbers name.
fn parse_cursor(epoch: Option<&str>, sequence: Option<&str>) -> Result<JournalCursor, JournalStoreError> {
    let epoch = epoch
        .and_then(|epoch| epoch.parse().ok())
        .and_then(NonZeroU64::new)
        .ok_or(JournalStoreError::Unavailable)?;
    let sequence = sequence
        .and_then(|sequence| sequence.parse().ok())
        .ok_or(JournalStoreError::Unavailable)?;
    Ok(JournalCursor {
        epoch: JournalEpoch::new(epoch),
        sequence: JournalSequence::new(sequence),
    })
}

/// The headers of a record leaving `cursor` durable and naming `authority`.
pub(crate) fn headers(cursor: JournalCursor, retry: Option<Retry>, authority: Option<u64>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Some(sequence) = authority {
        headers.insert(AUTHORITY_HEADER, sequence.to_string().as_str());
    }
    headers.insert(EPOCH_HEADER, cursor.epoch.get().to_string().as_str());
    headers.insert(SEQUENCE_HEADER, cursor.sequence.get().to_string().as_str());
    if let Some(retry) = retry {
        let value = format!(
            "{}:{}:{}",
            retry.expected.epoch.get(),
            retry.expected.sequence.get(),
            retry.digest
        );
        headers.insert(RETRY_HEADER, value.as_str());
    }
    headers
}

fn parse_retry(value: &str) -> Result<Retry, JournalStoreError> {
    let mut parts = value.split(':');
    let (epoch, sequence, Some(digest), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(JournalStoreError::Unavailable);
    };
    Ok(Retry {
        expected: parse_cursor(epoch, sequence)?,
        digest: ContentHash::parse(digest).ok_or(JournalStoreError::Unavailable)?,
    })
}

#[cfg(test)]
mod tests;
