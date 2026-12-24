//! Git's index file read as data: which paths are tracked and which are
//! gitlinks.

use trogonai_harness_host::CancelToken;

use crate::discovery_budget::RepositoryBudget;
use crate::discovery_budget::RepositoryLimitError;

mod constants;
pub(crate) use constants::MAX_INDEX_BYTES;
use constants::{MODE_GITLINK, MODE_TYPE_MASK};

/// The object id format the repository was created with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum HashFormat {
    #[default]
    Sha1,
    Sha256,
}

impl HashFormat {
    const fn len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
        }
    }
}

/// One path the index records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexEntry {
    /// Relative to the worktree root, as stored in the index.
    pub(crate) path: String,
    /// A submodule commit rather than a file.
    pub(crate) gitlink: bool,
}

/// Why an index cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexUnavailable {
    ResourceLimit(RepositoryLimitError),
    Cancelled,
    Truncated,
    Signature,
    Version,
    ExtendedFlags,
    Prefix,
    EmptyPath,
    Split,
    Sparse,
    RequiredExtension,
}

impl From<RepositoryLimitError> for IndexUnavailable {
    fn from(limit: RepositoryLimitError) -> Self {
        Self::ResourceLimit(limit)
    }
}

fn check_cancelled(cancel: &CancelToken) -> Result<(), IndexUnavailable> {
    if cancel.is_cancelled() {
        Err(IndexUnavailable::Cancelled)
    } else {
        Ok(())
    }
}

fn path_end(
    bytes: &[u8],
    prefix_len: usize,
    budget: &RepositoryBudget,
    cancel: &CancelToken,
) -> Result<usize, IndexUnavailable> {
    for (offset, &byte) in bytes.iter().enumerate() {
        if offset % 1024 == 0 {
            check_cancelled(cancel)?;
        }
        if byte == 0 {
            return Ok(offset);
        }
        let length = prefix_len
            .checked_add(offset)
            .and_then(|length| length.checked_add(1))
            .ok_or(RepositoryLimitError::PathBytes)?;
        budget.path(length)?;
    }
    Err(IndexUnavailable::Truncated)
}

fn charge_path(budget: &mut RepositoryBudget, length: usize) -> Result<(), IndexUnavailable> {
    budget.path(length)?;
    let copied_bytes = length.checked_mul(3).ok_or(RepositoryLimitError::DecodedNameBytes)?;
    budget.names(copied_bytes)?;
    Ok(())
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        if len > self.data.len() - self.pos {
            return None;
        }
        let bytes = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Some(bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    /// Git's `decode_varint`, used by version 4 path compression.
    fn varint(&mut self) -> Option<usize> {
        let mut byte = self.take(1)?[0];
        let mut value = usize::from(byte & 0x7f);
        while byte & 0x80 != 0 {
            value = value.checked_add(1)?;
            if value > usize::MAX >> 7 {
                return None;
            }
            byte = self.take(1)?[0];
            value = (value << 7) | usize::from(byte & 0x7f);
        }
        Some(value)
    }

    fn remaining(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }
}

/// Reads the entries of an index, unmerged paths once each, in index order.
///
/// A path that is not UTF-8 is left out: the walk names entries as text, so
/// such a path could never be matched against one it finds.
pub(crate) fn parse_index(
    data: &[u8],
    hash: HashFormat,
    budget: &mut RepositoryBudget,
    cancel: &CancelToken,
) -> Result<Vec<IndexEntry>, IndexUnavailable> {
    check_cancelled(cancel)?;
    let hash_len = hash.len();
    if data.len() < 12 + hash_len {
        return Err(IndexUnavailable::Truncated);
    }
    let mut reader = Reader {
        data: &data[..data.len() - hash_len],
        pos: 0,
    };
    let truncated = IndexUnavailable::Truncated;
    if reader.take(4).ok_or(truncated)? != b"DIRC" {
        return Err(IndexUnavailable::Signature);
    }
    let version = reader.u32().ok_or(truncated)?;
    if !(2..=4).contains(&version) {
        return Err(IndexUnavailable::Version);
    }
    let count = reader.u32().ok_or(truncated)? as usize;
    if count > reader.remaining().len() / (44 + hash_len) {
        return Err(truncated);
    }
    budget.records(count)?;

    let mut entries: Vec<IndexEntry> = Vec::with_capacity(count);
    let mut previous: Vec<u8> = Vec::new();
    let mut last_kept: Option<Vec<u8>> = None;
    for _ in 0..count {
        check_cancelled(cancel)?;
        let start = reader.pos;
        reader.take(24).ok_or(truncated)?;
        let mode = reader.u32().ok_or(truncated)?;
        reader.take(12 + hash_len).ok_or(truncated)?;
        let flags = reader.u16().ok_or(truncated)?;
        if flags & 0x4000 != 0 {
            if version < 3 {
                return Err(IndexUnavailable::ExtendedFlags);
            }
            reader.u16().ok_or(truncated)?;
        }
        let stage = (flags >> 12) & 0x3;

        let path = if version == 4 {
            let strip = reader.varint().ok_or(IndexUnavailable::Prefix)?;
            if strip > previous.len() {
                return Err(IndexUnavailable::Prefix);
            }
            let rest = reader.remaining();
            let prefix_len = previous.len() - strip;
            let end = path_end(rest, prefix_len, budget, cancel)?;
            let length = prefix_len.checked_add(end).ok_or(RepositoryLimitError::PathBytes)?;
            charge_path(budget, length)?;
            let mut path = Vec::with_capacity(length);
            path.extend_from_slice(&previous[..prefix_len]);
            path.extend_from_slice(&rest[..end]);
            reader.pos += end + 1;
            path
        } else {
            let rest = reader.remaining();
            let end = path_end(rest, 0, budget, cancel)?;
            charge_path(budget, end)?;
            let name = rest[..end].to_vec();
            let fixed = reader.pos - start;
            let size = (fixed + name.len() + 8) & !7;
            if size > reader.data.len() - start {
                return Err(truncated);
            }
            reader.pos = start + size;
            name
        };
        if path.is_empty() {
            return Err(IndexUnavailable::EmptyPath);
        }
        previous.clone_from(&path);
        if stage != 0 && last_kept.as_deref() == Some(path.as_slice()) {
            continue;
        }
        last_kept = Some(path.clone());
        if let Ok(path) = String::from_utf8(path) {
            entries.push(IndexEntry {
                path,
                gitlink: mode & MODE_TYPE_MASK == MODE_GITLINK,
            });
        }
    }

    while reader.pos < reader.data.len() {
        check_cancelled(cancel)?;
        budget.records(1)?;
        let name = reader.take(4).ok_or(truncated)?;
        let size = reader.u32().ok_or(truncated)? as usize;
        if !name[0].is_ascii_uppercase() {
            return Err(match name {
                b"link" => IndexUnavailable::Split,
                b"sdir" => IndexUnavailable::Sparse,
                _ => IndexUnavailable::RequiredExtension,
            });
        }
        reader.take(size).ok_or(truncated)?;
    }
    check_cancelled(cancel)?;
    Ok(entries)
}

#[cfg(test)]
pub(crate) mod build;

#[cfg(test)]
#[path = "index_budget_tests.rs"]
mod budget_tests;

#[cfg(test)]
mod tests;
