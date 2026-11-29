//! What every journal record carries, so one read of the last record is the
//! whole head.

use std::num::NonZeroU64;

use async_nats::HeaderMap;
use trogonai_harness_host::journal::{JournalCursor, JournalEpoch, JournalSequence, JournalStoreError};
use trogonai_harness_types::hash::ContentHash;

use crate::constants::{EPOCH_HEADER, RETRY_HEADER, SEQUENCE_HEADER};

/// The most recent append, kept on every later record so an exact retry is
/// recognised after a checkpoint or another record has landed on top of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Retry {
    pub(crate) expected: JournalCursor,
    pub(crate) digest: ContentHash,
}

/// A journal's state as its last record states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Head {
    /// The stream sequence of the last record, or zero for no record. Every
    /// write is guarded on it, so any record landing in between refuses it.
    pub(crate) guard: u64,
    pub(crate) cursor: JournalCursor,
    pub(crate) retry: Option<Retry>,
}

impl Head {
    pub(crate) fn empty() -> Self {
        Self {
            guard: 0,
            cursor: JournalCursor::INITIAL,
            retry: None,
        }
    }

    pub(crate) fn from_record(guard: u64, headers: &HeaderMap) -> Result<Self, JournalStoreError> {
        let cursor = cursor(headers)?;
        let retry = headers
            .get(RETRY_HEADER)
            .map(|value| parse_retry(value.as_str()))
            .transpose()?;
        Ok(Self { guard, cursor, retry })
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

/// The headers of a record leaving `cursor` durable.
pub(crate) fn headers(cursor: JournalCursor, retry: Option<Retry>) -> HeaderMap {
    let mut headers = HeaderMap::new();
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
mod tests {
    use super::*;

    #[test]
    fn a_record_states_its_whole_head() {
        let cursor = JournalCursor {
            epoch: JournalEpoch::new(NonZeroU64::new(3).unwrap()),
            sequence: JournalSequence::new(7),
        };
        let retry = Retry {
            expected: JournalCursor {
                sequence: JournalSequence::new(6),
                ..cursor
            },
            digest: ContentHash::of(b"event"),
        };
        let head = Head::from_record(42, &headers(cursor, Some(retry))).unwrap();
        assert_eq!(
            head,
            Head {
                guard: 42,
                cursor,
                retry: Some(retry)
            }
        );
        assert_eq!(Head::from_record(1, &headers(cursor, None)).unwrap().retry, None);
    }

    #[test]
    fn a_record_without_a_head_is_unreadable() {
        assert_eq!(
            Head::from_record(1, &HeaderMap::new()),
            Err(JournalStoreError::Unavailable)
        );
        let mut zero_epoch = headers(Head::empty().cursor, None);
        zero_epoch.insert(EPOCH_HEADER, "0");
        assert_eq!(Head::from_record(1, &zero_epoch), Err(JournalStoreError::Unavailable));
        let mut torn = headers(Head::empty().cursor, None);
        torn.insert(RETRY_HEADER, "1:0");
        assert_eq!(Head::from_record(1, &torn), Err(JournalStoreError::Unavailable));
    }
}
