//! A replay store kept in memory, for tests in this crate.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_types::ArtifactHandle;

use super::{ReplaySpoolFile, ReplaySpoolStore, SPOOL_SUFFIX, SpoolError};

#[derive(Debug, Default)]
struct MemoryStoreState {
    files: HashMap<String, Vec<u8>>,
    minted: usize,
}

/// A replay store kept in memory, standing in for a session's own in tests.
#[derive(Debug, Default)]
pub(crate) struct MemoryStore {
    state: Mutex<MemoryStoreState>,
}

impl MemoryStore {
    pub(crate) fn names(&self) -> Vec<String> {
        let state = self.state.lock().expect("the store is not poisoned");
        let mut names: Vec<String> = state.files.keys().cloned().collect();
        names.sort();
        names
    }

    pub(crate) fn bytes(&self, name: &str) -> Option<Vec<u8>> {
        self.state
            .lock()
            .expect("the store is not poisoned")
            .files
            .get(name)
            .cloned()
    }
}

struct MemoryFile {
    store: Arc<MemoryStore>,
    name: String,
}

#[async_trait]
impl ReplaySpoolFile for MemoryFile {
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), SpoolError> {
        let mut state = self.store.state.lock().expect("the store is not poisoned");
        let file = state.files.get_mut(&self.name).ok_or(SpoolError::NotFound)?;
        file.extend_from_slice(bytes);
        Ok(())
    }

    async fn sync(&mut self) -> Result<(), SpoolError> {
        Ok(())
    }

    async fn size_bytes(&mut self) -> Result<usize, SpoolError> {
        let state = self.store.state.lock().expect("the store is not poisoned");
        state.files.get(&self.name).map(Vec::len).ok_or(SpoolError::NotFound)
    }

    async fn read_range(&mut self, offset: usize, len: usize) -> Result<Vec<u8>, SpoolError> {
        let state = self.store.state.lock().expect("the store is not poisoned");
        let file = state.files.get(&self.name).ok_or(SpoolError::NotFound)?;
        let start = offset.min(file.len());
        let end = start.saturating_add(len).min(file.len());
        Ok(file[start..end].to_vec())
    }
}

#[async_trait]
impl ReplaySpoolStore for Arc<MemoryStore> {
    async fn create_spool(&self) -> Result<(ArtifactHandle, Box<dyn ReplaySpoolFile>), SpoolError> {
        let name = {
            let mut state = self.state.lock().expect("the store is not poisoned");
            state.minted += 1;
            let name = format!("trogonai-command-replay-{}{SPOOL_SUFFIX}", state.minted);
            if state.files.contains_key(&name) {
                return Err(SpoolError::AlreadyExists);
            }
            state.files.insert(name.clone(), Vec::new());
            name
        };
        let handle = ArtifactHandle::new(name.clone(), SPOOL_SUFFIX)
            .map_err(|_| SpoolError::Refused("a minted name has the suffix".to_owned()))?;
        Ok((
            handle,
            Box::new(MemoryFile {
                store: Arc::clone(self),
                name,
            }),
        ))
    }

    async fn open_spool(&self, handle: &ArtifactHandle) -> Result<Box<dyn ReplaySpoolFile>, SpoolError> {
        let state = self.state.lock().expect("the store is not poisoned");
        if !state.files.contains_key(handle.as_str()) {
            return Err(SpoolError::NotFound);
        }
        Ok(Box::new(MemoryFile {
            store: Arc::clone(self),
            name: handle.as_str().to_owned(),
        }))
    }

    async fn rename(&self, from: &ArtifactHandle, to: &ArtifactHandle) -> Result<(), SpoolError> {
        let mut state = self.state.lock().expect("the store is not poisoned");
        let bytes = state.files.remove(from.as_str()).ok_or(SpoolError::NotFound)?;
        state.files.insert(to.as_str().to_owned(), bytes);
        Ok(())
    }

    async fn delete(&self, handle: &ArtifactHandle) -> Result<(), SpoolError> {
        let mut state = self.state.lock().expect("the store is not poisoned");
        state
            .files
            .remove(handle.as_str())
            .map(|_| ())
            .ok_or(SpoolError::NotFound)
    }

    async fn has_indeterminate_entry(&self, handle: &ArtifactHandle) -> bool {
        let state = self.state.lock().expect("the store is not poisoned");
        state.files.contains_key(handle.as_str())
    }
}
