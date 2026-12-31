//! Keep a bounded set of snapshots that exceed the single-value KV budget.
//! Losing this cache only costs a replay. The event stream remains authoritative.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use trogon_decider_runtime::snapshot::EncodedSnapshot;

const KV_LIMIT: usize = 512 * 1024;
const CACHE_LIMIT: usize = 32 * 1024 * 1024;

struct Entry {
    key: String,
    revision: u64,
    snapshot: Arc<EncodedSnapshot>,
}

impl Entry {
    fn size(&self) -> usize {
        self.key.capacity() + self.snapshot.r#type.capacity() + self.snapshot.payload.capacity()
    }
}

#[derive(Clone, Default)]
pub(crate) struct Overflow(Arc<Mutex<VecDeque<Entry>>>);

impl Overflow {
    pub(super) fn get(&self, key: &str, revision: u64) -> Option<Arc<EncodedSnapshot>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|entry| entry.key == key && entry.revision == revision)
            .map(|entry| entry.snapshot.clone())
    }

    /// Return the original wire bytes for KV, or retain the snapshot locally.
    pub(super) fn stage(
        &self,
        key: &str,
        revision: u64,
        snapshot: EncodedSnapshot,
    ) -> std::io::Result<Option<Vec<u8>>> {
        if snapshot.payload.len() <= KV_LIMIT {
            let value = snapshot.clone().into_bytes().map_err(std::io::Error::other)?;
            if value.len() <= KV_LIMIT {
                return Ok(Some(value));
            }
        }
        self.insert(key, revision, snapshot, CACHE_LIMIT);
        Ok(None)
    }

    fn insert(&self, key: &str, revision: u64, snapshot: EncodedSnapshot, limit: usize) {
        let entry = Entry {
            key: key.to_owned(),
            revision,
            snapshot: Arc::new(snapshot),
        };
        if entry.size() > limit {
            return;
        }
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // Deferred command writes can finish out of order.
        if let Some(index) = entries.iter().position(|old| old.key == key) {
            let old = &entries[index];
            if old.revision > revision
                || (old.revision == revision && old.snapshot.position.as_u64() >= entry.snapshot.position.as_u64())
            {
                return;
            }
            entries.remove(index);
        }
        let mut size = entries.iter().map(Entry::size).sum::<usize>() + entry.size();
        while size > limit {
            let Some(old) = entries.pop_front() else { break };
            size -= old.size();
        }
        entries.push_back(entry);
    }
}

#[cfg(test)]
mod tests;
