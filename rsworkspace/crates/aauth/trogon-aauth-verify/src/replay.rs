//! Replay-protection store: records with TTLs that admit a `jti` or PoP nonce
//! once, and record which server nonces were issued.
//!
//! [`ReplayStore`] has two implementations. [`InMemoryReplayStore`] is
//! process-local, so a multi-replica deployment accepts the same record once
//! per replica: it is complete for a single process and for tests only.
//! `nats_kv::NatsKvReplayStore`, behind the `nats-kv` feature, keeps the
//! records in the shared `AAUTH_REPLAY` bucket, so every instance refuses a
//! record any other instance already accepted.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

/// The record that admits a client-chosen `value` once for the key with
/// thumbprint `jkt`, under `namespace`. The value is digested so it always
/// yields a valid NATS KV key, and scoped to the signing key so one presenter
/// cannot burn another's value.
pub(crate) fn scoped_replay_key(namespace: &str, jkt: &str, value: &str) -> String {
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()));
    format!("{namespace}.{jkt}.{digest}")
}

#[async_trait]
pub trait ReplayStore: Send + Sync {
    /// Returns `Ok(true)` if `key` was newly inserted and is fresh, `Ok(false)`
    /// if it was already seen. `ttl_secs` is the maximum lifetime of the record.
    async fn check_and_insert(&self, key: &str, ttl_secs: u32) -> Result<bool, ReplayError>;

    /// Returns whether a live record exists under `key`, without creating one.
    async fn contains(&self, key: &str) -> Result<bool, ReplayError>;
}

#[async_trait]
impl<T: ReplayStore + ?Sized> ReplayStore for Arc<T> {
    async fn check_and_insert(&self, key: &str, ttl_secs: u32) -> Result<bool, ReplayError> {
        (**self).check_and_insert(key, ttl_secs).await
    }

    async fn contains(&self, key: &str) -> Result<bool, ReplayError> {
        (**self).contains(key).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// The in-memory variant: its Mutex got poisoned by a panic on another
    /// thread. The store cannot recover; callers should treat the request as
    /// failed-closed.
    #[error("replay store mutex poisoned")]
    MutexPoisoned,
    /// A shared backend could not record or check the key. Callers treat the
    /// request as failed-closed.
    #[error("replay store backend failure")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Best-effort in-memory replay protection: complete for a single process or
/// unit tests, and partial for a multi-replica deployment, where each replica
/// keeps its own map and a record is therefore accepted once per replica.
pub struct InMemoryReplayStore {
    inner: Mutex<HashMap<String, i64>>,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for InMemoryReplayStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryReplayStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            clock: Box::new(|| {
                let secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                i64::try_from(secs).unwrap_or(i64::MAX)
            }),
        }
    }

    /// Inject a deterministic clock (tests only).
    #[must_use]
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn gc(&self, map: &mut HashMap<String, i64>) {
        let now = self.now();
        map.retain(|_, expires_at| *expires_at > now);
    }
}

#[async_trait]
impl ReplayStore for InMemoryReplayStore {
    async fn check_and_insert(&self, key: &str, ttl_secs: u32) -> Result<bool, ReplayError> {
        let mut map = self.inner.lock().map_err(|_| ReplayError::MutexPoisoned)?;
        self.gc(&mut map);
        let expires_at = self.now().saturating_add(i64::from(ttl_secs));
        if map.contains_key(key) {
            return Ok(false);
        }
        map.insert(key.to_string(), expires_at);
        Ok(true)
    }

    async fn contains(&self, key: &str) -> Result<bool, ReplayError> {
        let mut map = self.inner.lock().map_err(|_| ReplayError::MutexPoisoned)?;
        self.gc(&mut map);
        Ok(map.contains_key(key))
    }
}

#[cfg(feature = "nats-kv")]
pub mod nats_kv;

#[cfg(test)]
mod tests;
