//! The bytes a session's subagent relationship index is stored as.
//!
//! Everything a reader is told is checked before it is handed back. The file is
//! written by an earlier run of the runtime and read after a crash, so a header that
//! survives a partial write says things a caller must not act on: a delivery
//! offset past the watermark, a pending allocation naming no slot, a slot that
//! is both occupied and on the free list. Each of those is refused here, and
//! the ones that can be made unrepresentable are: a pending operation carries
//! its child and its slot or does not exist, and a slot is occupied or free
//! rather than a flag beside four fields that half apply.

use crate::constants::EPOCH_SCHEMA_VERSION;
pub use crate::constants::HEADER_MAGIC;
use crate::constants::HEADER_SCHEMA_VERSION;
use crate::constants::LEGACY_SCHEMA_VERSION;
use crate::constants::MAX_CHILD_BYTES;
pub use crate::constants::MAX_HEADER_BYTES;
pub use crate::constants::MAX_PAGE_BYTES;
pub use crate::constants::NO_SLOT;
pub use crate::constants::PAGE_MAGIC;
pub use crate::constants::PAGE_SLOTS;

use trogonai_harness_types::SubagentId;

/// Bytes that are not an index this build can act on.
///
/// A reader that finds any of them rebuilds the index rather than repairing it, so nothing
/// downstream branches on which check failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the relationship index is not readable")]
pub struct InvalidIndexError;

/// The former name of [`InvalidIndexError`].
pub type InvalidIndex = InvalidIndexError;

/// Which half-finished slot-list edit a header is carrying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PendingKind {
    /// A slot was being taken for a child.
    Allocate,
    /// A slot was being given back.
    Free,
}

impl PendingKind {
    /// The byte the format stores this as.
    const fn tag(self) -> u8 {
        match self {
            Self::Allocate => 1,
            Self::Free => 2,
        }
    }
}

/// A slot-list edit that had started when the last write landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// Which way the edit was going.
    pub kind: PendingKind,
    /// The slot being taken or given back.
    pub slot: u64,
    /// What the free list's head was to become.
    pub next_free: u64,
    /// The child the slot is about.
    pub child: SubagentId,
}

/// What is known about the migration that filled this index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Migration {
    /// Which file the offset is into.
    pub inode: u64,
    /// How long that file was.
    pub size: u64,
    /// When it last changed.
    pub mtime_ns: i128,
    /// How far into it the migration has read.
    pub offset: u64,
}

/// The header file of one session's relationship index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// Which run of the storage layout the pages belong to.
    pub storage_epoch: u64,
    /// How many times the index has been rewritten.
    pub generation: u64,
    /// One past the highest slot ever allocated.
    pub high_watermark: u64,
    /// How many slots are occupied, or [`None`] when the file predates the
    /// count and it has to be recomputed before anything relies on it.
    pub active_count: Option<u64>,
    /// The head of the free list.
    pub free_head: u64,
    /// How far delivery has read into the slots.
    pub delivery_offset: u64,
    /// What is known about the migration that filled this index.
    pub migration: Migration,
    /// The slot-list edit that had started when the last write landed.
    pub pending: Option<Pending>,
}

impl Default for Header {
    fn default() -> Self {
        Self {
            storage_epoch: 0,
            generation: 0,
            high_watermark: 0,
            active_count: Some(0),
            free_head: NO_SLOT,
            delivery_offset: 0,
            migration: Migration::default(),
            pending: None,
        }
    }
}

impl Header {
    /// Writes the header out.
    ///
    /// # Panics
    ///
    /// When the active count is unknown, so a header read from an older
    /// schema is never written back without its count recomputed.
    #[expect(
        clippy::expect_used,
        reason = "writing a header whose active count nobody recomputed would store a count readers trust, so encoding refuses it outright"
    )]
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let active_count = self
            .active_count
            .expect("a header is only written once its active count is known");

        let mut bytes = Vec::with_capacity(MAX_HEADER_BYTES);
        bytes.extend_from_slice(HEADER_MAGIC);
        bytes.extend_from_slice(&HEADER_SCHEMA_VERSION.to_le_bytes());
        bytes.extend_from_slice(&self.storage_epoch.to_le_bytes());
        bytes.extend_from_slice(&self.generation.to_le_bytes());
        bytes.extend_from_slice(&self.high_watermark.to_le_bytes());
        bytes.extend_from_slice(&active_count.to_le_bytes());
        bytes.extend_from_slice(&self.free_head.to_le_bytes());
        bytes.extend_from_slice(&self.delivery_offset.to_le_bytes());
        bytes.extend_from_slice(&self.migration.inode.to_le_bytes());
        bytes.extend_from_slice(&self.migration.size.to_le_bytes());
        bytes.extend_from_slice(&self.migration.mtime_ns.to_le_bytes());
        bytes.extend_from_slice(&self.migration.offset.to_le_bytes());
        match &self.pending {
            None => {
                bytes.push(0);
                bytes.extend_from_slice(&NO_SLOT.to_le_bytes());
                bytes.extend_from_slice(&NO_SLOT.to_le_bytes());
                bytes.extend_from_slice(&0u16.to_le_bytes());
            }
            Some(pending) => {
                bytes.push(pending.kind.tag());
                bytes.extend_from_slice(&pending.slot.to_le_bytes());
                bytes.extend_from_slice(&pending.next_free.to_le_bytes());
                write_child(&mut bytes, &pending.child);
            }
        }
        bytes
    }

    /// Reads a header back.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidIndexError`] for anything that is not a header this build
    /// can act on, including one whose own numbers contradict each other.
    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidIndexError> {
        let mut cursor = ByteCursor::new(bytes);
        if cursor.take(HEADER_MAGIC.len())? != HEADER_MAGIC {
            return Err(InvalidIndexError);
        }
        let version = cursor.read_u32()?;
        if !matches!(
            version,
            LEGACY_SCHEMA_VERSION | EPOCH_SCHEMA_VERSION | HEADER_SCHEMA_VERSION
        ) {
            return Err(InvalidIndexError);
        }

        let storage_epoch = if version >= EPOCH_SCHEMA_VERSION {
            cursor.read_u64()?
        } else {
            0
        };
        let generation = cursor.read_u64()?;
        let high_watermark = cursor.read_u64()?;
        let active_count = if version == HEADER_SCHEMA_VERSION {
            Some(cursor.read_u64()?)
        } else {
            None
        };
        let free_head = cursor.read_u64()?;
        let delivery_offset = cursor.read_u64()?;
        let migration = Migration {
            inode: cursor.read_u64()?,
            size: cursor.read_u64()?,
            mtime_ns: cursor.read_i128()?,
            offset: cursor.read_u64()?,
        };

        let kind = match cursor.read_u8()? {
            0 => None,
            1 => Some(PendingKind::Allocate),
            2 => Some(PendingKind::Free),
            _ => return Err(InvalidIndexError),
        };
        let slot = cursor.read_u64()?;
        let next_free = cursor.read_u64()?;
        let child = cursor.read_child()?;
        if !cursor.done() {
            return Err(InvalidIndexError);
        }

        let pending = match kind {
            None => {
                if slot != NO_SLOT || next_free != NO_SLOT || !child.is_empty() {
                    return Err(InvalidIndexError);
                }
                None
            }
            Some(kind) => {
                if slot == NO_SLOT {
                    return Err(InvalidIndexError);
                }
                Some(Pending {
                    kind,
                    slot,
                    next_free,
                    child: SubagentId::new(child).map_err(|_| InvalidIndexError)?,
                })
            }
        };

        if active_count.is_some_and(|count| count > high_watermark) {
            return Err(InvalidIndexError);
        }
        if delivery_offset > high_watermark {
            return Err(InvalidIndexError);
        }
        if migration.offset > migration.size {
            return Err(InvalidIndexError);
        }

        Ok(Self {
            storage_epoch,
            generation,
            high_watermark,
            active_count,
            free_head,
            delivery_offset,
            migration,
            pending,
        })
    }
}

/// One of the sixty-four places a page keeps a child.
///
/// Neither combination can be written down here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    /// Nothing is stored here, and this is where the free list goes next.
    Free {
        /// The next slot on the free list, or [`NO_SLOT`] at its end.
        next_free: u64,
    },
    /// A child session is stored here.
    Occupied {
        /// Which child.
        child: SubagentId,
    },
}

impl Default for Slot {
    fn default() -> Self {
        Self::Free { next_free: NO_SLOT }
    }
}

/// One page of the relationship index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Which page this is.
    pub number: u64,
    /// Which run of the storage layout it belongs to.
    pub storage_epoch: u64,
    /// Its slots, in the order they are stored.
    pub slots: [Slot; PAGE_SLOTS],
}

impl Page {
    /// An empty page.
    #[must_use]
    pub fn new(number: u64, storage_epoch: u64) -> Self {
        Self {
            number,
            storage_epoch,
            slots: std::array::from_fn(|_| Slot::default()),
        }
    }

    /// Writes the page out.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(MAX_PAGE_BYTES);
        bytes.extend_from_slice(PAGE_MAGIC);
        bytes.extend_from_slice(&EPOCH_SCHEMA_VERSION.to_le_bytes());
        bytes.extend_from_slice(&self.number.to_le_bytes());
        bytes.extend_from_slice(&self.storage_epoch.to_le_bytes());
        for slot in &self.slots {
            match slot {
                Slot::Free { next_free } => {
                    bytes.push(0);
                    bytes.extend_from_slice(&next_free.to_le_bytes());
                    bytes.extend_from_slice(&0u16.to_le_bytes());
                }
                Slot::Occupied { child } => {
                    bytes.push(1);
                    bytes.extend_from_slice(&NO_SLOT.to_le_bytes());
                    write_child(&mut bytes, child);
                }
            }
        }
        bytes
    }

    /// Reads a page back, against the page it was supposed to be.
    ///
    /// The number and the epoch are checked rather than trusted: a page file
    /// read from the wrong path, or left behind by an earlier storage epoch, is
    /// a page whose slot numbers mean something else entirely.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidIndexError`] for anything that is not the page that was
    /// asked for.
    pub fn decode(bytes: &[u8], expected_number: u64, expected_storage_epoch: u64) -> Result<Self, InvalidIndexError> {
        let mut cursor = ByteCursor::new(bytes);
        if cursor.take(PAGE_MAGIC.len())? != PAGE_MAGIC {
            return Err(InvalidIndexError);
        }
        let version = cursor.read_u32()?;
        if !matches!(version, LEGACY_SCHEMA_VERSION | EPOCH_SCHEMA_VERSION) {
            return Err(InvalidIndexError);
        }
        let number = cursor.read_u64()?;
        if number != expected_number {
            return Err(InvalidIndexError);
        }
        let storage_epoch = if version == EPOCH_SCHEMA_VERSION {
            cursor.read_u64()?
        } else {
            0
        };
        if storage_epoch != expected_storage_epoch {
            return Err(InvalidIndexError);
        }

        let mut slots = Vec::with_capacity(PAGE_SLOTS);
        for _ in 0..PAGE_SLOTS {
            let occupied = match cursor.read_u8()? {
                0 => false,
                1 => true,
                _ => return Err(InvalidIndexError),
            };
            let next_free = cursor.read_u64()?;
            let child = cursor.read_child()?;
            if occupied {
                if next_free != NO_SLOT {
                    return Err(InvalidIndexError);
                }
                slots.push(Slot::Occupied {
                    child: SubagentId::new(child).map_err(|_| InvalidIndexError)?,
                });
            } else {
                if !child.is_empty() {
                    return Err(InvalidIndexError);
                }
                slots.push(Slot::Free { next_free });
            }
        }
        if !cursor.done() {
            return Err(InvalidIndexError);
        }

        Ok(Self {
            number,
            storage_epoch,
            slots: slots.try_into().map_err(|_| InvalidIndexError)?,
        })
    }
}

/// A child identifier, written after its length in two bytes.
#[expect(
    clippy::expect_used,
    reason = "a SubagentId is held to the session id shape, at most 255 bytes, so its length always fits in two bytes"
)]
fn write_child(bytes: &mut Vec<u8>, child: &SubagentId) {
    let child = child.as_str().as_bytes();
    let child_len = u16::try_from(child.len()).expect("a child identifier is at most 255 bytes long");
    bytes.extend_from_slice(&child_len.to_le_bytes());
    bytes.extend_from_slice(child);
}

/// What the page with this number is called on disk.
#[must_use]
pub fn page_file_name(number: u64) -> String {
    let mut name = String::from("relationship-page-");
    name.push_str(&trogonai_harness_types::hex::encode(&number.to_be_bytes()));
    name.push_str(".bin");
    name
}

/// A walk through stored bytes that cannot walk off the end of them.
struct ByteCursor<'bytes> {
    bytes: &'bytes [u8],
    offset: usize,
}

impl<'bytes> ByteCursor<'bytes> {
    const fn new(bytes: &'bytes [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'bytes [u8], InvalidIndexError> {
        let end = self.offset.checked_add(len).ok_or(InvalidIndexError)?;
        let taken = self.bytes.get(self.offset..end).ok_or(InvalidIndexError)?;
        self.offset = end;
        Ok(taken)
    }

    fn read_u8(&mut self) -> Result<u8, InvalidIndexError> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, InvalidIndexError> {
        let raw: [u8; 2] = self.take(2)?.try_into().map_err(|_| InvalidIndexError)?;
        Ok(u16::from_le_bytes(raw))
    }

    fn read_u32(&mut self) -> Result<u32, InvalidIndexError> {
        let raw: [u8; 4] = self.take(4)?.try_into().map_err(|_| InvalidIndexError)?;
        Ok(u32::from_le_bytes(raw))
    }

    fn read_u64(&mut self) -> Result<u64, InvalidIndexError> {
        let raw: [u8; 8] = self.take(8)?.try_into().map_err(|_| InvalidIndexError)?;
        Ok(u64::from_le_bytes(raw))
    }

    fn read_i128(&mut self) -> Result<i128, InvalidIndexError> {
        let raw: [u8; 16] = self.take(16)?.try_into().map_err(|_| InvalidIndexError)?;
        Ok(i128::from_le_bytes(raw))
    }

    /// A length-prefixed child identifier, as text.
    ///
    /// The length is checked against what a child identifier may be before the
    /// bytes are taken, so a corrupt length is refused rather than read
    /// against.
    fn read_child(&mut self) -> Result<&'bytes str, InvalidIndexError> {
        let len = usize::from(self.read_u16()?);
        if len > MAX_CHILD_BYTES {
            return Err(InvalidIndexError);
        }
        std::str::from_utf8(self.take(len)?).map_err(|_| InvalidIndexError)
    }

    const fn done(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

#[cfg(test)]
#[path = "relationship_index_tests.rs"]
mod tests;
