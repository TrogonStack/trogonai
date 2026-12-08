//! Legacy queue content the drain cannot move into a queue stream.
//!
//! Bad content is copied verbatim to its own key in the retired KV bucket
//! before the legacy entry is deleted, so it is kept for inspection without
//! blocking the replies around it. The key names the Board, the legacy entry
//! revision, the slot inside that entry, and the reason:
//! `quarantine.{board}.{revision}.{slot}.{reason}`.

use std::fmt;

use anyhow::Result;
use async_nats::jetstream::kv;

use super::constants::QUARANTINE_KEY_PREFIX;

/// Why a legacy queue item was set aside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QuarantineReason {
    /// The entry or the item does not decode as a legacy queue item.
    Malformed,
    /// The item names a thread id that has no queue subject.
    InvalidThread,
    /// Another reply in the thread's queue already uses the item's id.
    DuplicateId,
    /// The thread's queue rejected the item.
    Invalid,
}

impl QuarantineReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::InvalidThread => "invalid_thread",
            Self::DuplicateId => "duplicate_id",
            Self::Invalid => "invalid",
        }
    }
}

/// Where the quarantined content sat inside the legacy entry.
#[derive(Clone, Copy, Debug)]
pub(super) enum Slot {
    /// The whole entry, when it does not decode as a list of items.
    Entry,
    /// One item, by its position in the list.
    Item(usize),
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entry => f.write_str("entry"),
            Self::Item(index) => write!(f, "{index}"),
        }
    }
}

/// One revision of one Board's legacy queue entry.
pub(super) struct LegacyEntry<'a> {
    pub(super) bucket: &'a kv::Store,
    pub(super) board: &'a str,
    pub(super) revision: u64,
}

impl LegacyEntry<'_> {
    pub(super) fn quarantine_key(&self, slot: Slot, reason: QuarantineReason) -> String {
        format!(
            "{QUARANTINE_KEY_PREFIX}.{}.{}.{slot}.{}",
            self.board,
            self.revision,
            reason.as_str()
        )
    }

    /// Stores the content under its quarantine key. Safe to repeat: the same
    /// revision and slot always hold the same content.
    pub(super) async fn quarantine(
        &self,
        slot: Slot,
        reason: QuarantineReason,
        value: Vec<u8>,
        detail: &(dyn fmt::Display + Sync),
    ) -> Result<()> {
        let key = self.quarantine_key(slot, reason);
        match self.bucket.create(&key, value.into()).await {
            Ok(_) => {}
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        tracing::warn!(
            board = self.board,
            revision = self.revision,
            key,
            reason = reason.as_str(),
            %detail,
            "quarantined legacy Slack reply queue content"
        );
        Ok(())
    }
}
