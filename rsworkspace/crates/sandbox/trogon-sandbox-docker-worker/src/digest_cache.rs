//! Process-memory LRU of recently pulled snapshot digests for broker locality scoring.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use trogon_sandbox_contract::Digest;

struct CacheEntry {
    digest: Digest,
    image_id: Option<String>,
}

pub struct DigestCache {
    capacity: usize,
    order: Mutex<VecDeque<CacheEntry>>,
}

impl DigestCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            order: Mutex::new(VecDeque::new()),
        }
    }

    fn locked(&self) -> MutexGuard<'_, VecDeque<CacheEntry>> {
        self.order.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn touch(&self, digest: Digest) {
        self.record(digest, None);
    }

    pub(crate) fn record_import(&self, digest: Digest, image_id: String) {
        self.record(digest, Some(image_id));
    }

    fn record(&self, digest: Digest, image_id: Option<String>) {
        let mut order = self.locked();
        let previous = order
            .iter()
            .position(|entry| entry.digest == digest)
            .and_then(|index| order.remove(index));
        let image_id = image_id.or_else(|| previous.and_then(|entry| entry.image_id));
        order.push_front(CacheEntry { digest, image_id });
        while order.len() > self.capacity {
            order.pop_back();
        }
    }

    pub fn contains(&self, digest: &Digest) -> bool {
        self.locked().iter().any(|entry| &entry.digest == digest)
    }

    pub(crate) fn imported_image(&self, digest: &Digest) -> Option<String> {
        self.locked()
            .iter()
            .find(|entry| &entry.digest == digest)
            .and_then(|entry| entry.image_id.clone())
    }

    pub fn digests(&self) -> Vec<Digest> {
        self.locked().iter().map(|entry| entry.digest.clone()).collect()
    }
}

#[cfg(test)]
mod tests;
