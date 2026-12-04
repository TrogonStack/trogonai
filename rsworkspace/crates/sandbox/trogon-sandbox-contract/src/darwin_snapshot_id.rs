use sha2::{Digest as _, Sha256};

use crate::WorkerId;

/// A worker-local disk snapshot. The prefix routes restores back to the worker holding the disk.
pub struct DarwinSnapshotId;

impl DarwinSnapshotId {
    pub fn worker_prefix(worker: &WorkerId) -> String {
        let digest = Sha256::digest(worker.as_str().as_bytes());
        format!("dv1.{}.", hex::encode(&digest[..16]))
    }

    pub fn matches_worker(id: &str, worker: &WorkerId) -> bool {
        Self::capture_key(id, worker).is_some()
    }

    /// The stable request key shared by successive generations of the same named capture.
    pub fn capture_key<'a>(id: &'a str, worker: &WorkerId) -> Option<&'a str> {
        let prefix = Self::worker_prefix(worker);
        let suffix = id.strip_prefix(&prefix)?;
        let (key, generation) = suffix
            .split_once('.')
            .map_or((suffix, None), |(key, value)| (key, Some(value)));
        let hex = |text: &str, bytes: usize| {
            text.len() == bytes * 2 && text.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        };
        if !hex(key, 32) || generation.is_some_and(|value| !hex(value, 12)) {
            return None;
        }
        Some(&id[..prefix.len() + key.len()])
    }
}
