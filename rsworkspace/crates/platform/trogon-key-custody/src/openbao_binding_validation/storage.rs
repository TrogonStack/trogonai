//! Protected storage adapters for binding validation records.

#[cfg(any(test, feature = "test-support"))]
use std::collections::BTreeMap;
#[cfg(any(test, feature = "test-support"))]
use std::sync::{Arc, Mutex};

use async_nats::jetstream::kv::{self, CreateErrorKind};
use bytes::Bytes;

use super::records::ProtectedBindingRecordKey;

/// An immutable key/value store owned by the custody service.
///
/// Implementations must make `create` atomic. Creating the same key with the
/// same bytes is an idempotent success; creating it with different bytes must
/// fail. The store must not be the rebuildable projection bucket.
pub trait ProtectedBindingRecords: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn get(&self, key: &ProtectedBindingRecordKey)
    -> impl Future<Output = Result<Option<Vec<u8>>, Self::Error>> + Send;

    fn create(
        &self,
        key: &ProtectedBindingRecordKey,
        value: Vec<u8>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// JetStream KV-backed protected binding records.
#[derive(Clone, Debug)]
pub struct KvProtectedBindingRecords {
    store: kv::Store,
    prefix: String,
}

impl KvProtectedBindingRecords {
    pub fn new(store: kv::Store) -> Self {
        Self {
            store,
            prefix: "binding_validation.".to_string(),
        }
    }

    pub fn with_prefix(store: kv::Store, prefix: impl Into<String>) -> Self {
        Self {
            store,
            prefix: prefix.into(),
        }
    }

    fn key(&self, key: &ProtectedBindingRecordKey) -> String {
        format!("{}{}", self.prefix, key.storage_suffix())
    }
}

impl ProtectedBindingRecords for KvProtectedBindingRecords {
    type Error = KvProtectedBindingRecordsError;

    async fn get(&self, key: &ProtectedBindingRecordKey) -> Result<Option<Vec<u8>>, Self::Error> {
        Ok(self.store.get(self.key(key)).await?.map(|bytes| bytes.to_vec()))
    }

    async fn create(&self, key: &ProtectedBindingRecordKey, value: Vec<u8>) -> Result<(), Self::Error> {
        let key = self.key(key);
        match self.store.create(&key, Bytes::from(value.clone())).await {
            Ok(_) => Ok(()),
            Err(source) if source.kind() == CreateErrorKind::AlreadyExists => match self.store.get(&key).await? {
                Some(existing) if existing.as_ref() == value.as_slice() => Ok(()),
                _ => Err(KvProtectedBindingRecordsError::Conflict),
            },
            Err(source) => Err(source.into()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KvProtectedBindingRecordsError {
    #[error("protected binding record read failed: {0}")]
    Get(#[from] kv::EntryError),
    #[error("protected binding record create failed: {0}")]
    Create(#[from] kv::CreateError),
    #[error("protected binding record already exists with different content")]
    Conflict,
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug, Default)]
pub struct InMemoryProtectedBindingRecords {
    records: Arc<Mutex<BTreeMap<ProtectedBindingRecordKey, Vec<u8>>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl ProtectedBindingRecords for InMemoryProtectedBindingRecords {
    type Error = InMemoryProtectedBindingRecordsError;

    async fn get(&self, key: &ProtectedBindingRecordKey) -> Result<Option<Vec<u8>>, Self::Error> {
        Ok(self
            .records
            .lock()
            .map_err(|_| InMemoryProtectedBindingRecordsError::LockPoisoned)?
            .get(key)
            .cloned())
    }

    async fn create(&self, key: &ProtectedBindingRecordKey, value: Vec<u8>) -> Result<(), Self::Error> {
        let mut records = self
            .records
            .lock()
            .map_err(|_| InMemoryProtectedBindingRecordsError::LockPoisoned)?;
        match records.get(key) {
            Some(existing) if existing == &value => Ok(()),
            Some(_) => Err(InMemoryProtectedBindingRecordsError::Conflict),
            None => {
                records.insert(key.clone(), value);
                Ok(())
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InMemoryProtectedBindingRecordsError {
    #[error("protected binding record lock is poisoned")]
    LockPoisoned,
    #[error("protected binding record already exists with different content")]
    Conflict,
}
