#![allow(clippy::expect_used)]

use std::any::Any;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use trogonai_harness_host::{HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, Stat};

pub struct Observer {
    receipt: PathBuf,
    release: PathBuf,
    started: Instant,
    active: AtomicBool,
    armed: AtomicBool,
    latest_held: AtomicBool,
}

impl Observer {
    pub fn new(receipt: PathBuf, release: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            receipt,
            release,
            started: Instant::now(),
            active: AtomicBool::new(false),
            armed: AtomicBool::new(false),
            latest_held: AtomicBool::new(false),
        })
    }

    pub fn activate(&self, hold_sync: bool) {
        self.armed.store(hold_sync, Ordering::SeqCst);
        self.active.store(true, Ordering::SeqCst);
        self.note("append-started", "");
    }

    pub fn note(&self, event: &str, path: &str) {
        if self.active.load(Ordering::SeqCst) {
            let value = serde_json::json!({
                "event":event, "path":path, "clock":"worker-local", "pid":std::process::id(),
                "elapsed_ns":self.started.elapsed().as_nanos(),
            });
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.receipt)
                .expect("receipt is writable");
            writeln!(file, "{value}").expect("receipt is complete");
        }
    }

    fn after_sync(&self, path: &str, role: &str) -> Result<(), HostFailureError> {
        if role == "index.json" && self.latest_held.load(Ordering::SeqCst) && self.armed.swap(false, Ordering::SeqCst) {
            assert!(
                self.latest_held.load(Ordering::SeqCst),
                "the actual latest boundary remains held at index durability"
            );
            self.note("sync-held", path);
            let deadline = Instant::now() + Duration::from_secs(15);
            while !self.release.exists() {
                if Instant::now() >= deadline {
                    return Err(HostFailureError::Other("publication fixture sync gate expired".into()));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            self.note("sync-released", path);
        }
        Ok(())
    }
}

pub struct ObservedDir {
    inner: Arc<dyn PrivateDirHandle>,
    observer: Arc<Observer>,
    path: String,
}

impl ObservedDir {
    pub fn wrap(inner: Arc<dyn PrivateDirHandle>, observer: Arc<Observer>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            observer,
            path: String::new(),
        })
    }
    fn path(&self, name: &LeafName) -> String {
        if self.path.is_empty() {
            name.as_str().to_owned()
        } else {
            format!("{}/{}", self.path, name.as_str())
        }
    }
    fn dir(&self, name: &LeafName, inner: Arc<dyn PrivateDirHandle>) -> Arc<dyn PrivateDirHandle> {
        Arc::new(Self {
            inner,
            observer: self.observer.clone(),
            path: self.path(name),
        })
    }
    fn file(&self, name: &LeafName, inner: Box<dyn PrivateFileHandle>) -> Box<dyn PrivateFileHandle> {
        self.file_with_role(name, name, inner)
    }
    fn file_with_role(
        &self,
        name: &LeafName,
        role: &LeafName,
        inner: Box<dyn PrivateFileHandle>,
    ) -> Box<dyn PrivateFileHandle> {
        Box::new(ObservedFile {
            inner,
            observer: self.observer.clone(),
            path: self.path(name),
            role: role.as_str().to_owned(),
        })
    }
}

struct ObservedFile {
    inner: Box<dyn PrivateFileHandle>,
    observer: Arc<Observer>,
    path: String,
    role: String,
}

#[async_trait]
impl PrivateFileHandle for ObservedFile {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_all(limit).await
    }
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_range(offset, len).await
    }
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_all(bytes).await
    }
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_at(offset, bytes).await
    }
    async fn set_length(&mut self, length: u64) -> Result<(), HostFailureError> {
        self.inner.set_length(length).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.inner.sync().await?;
        self.observer.after_sync(&self.path, &self.role)
    }
    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        let result = self.inner.try_lock().await;
        if self.path.ends_with("/latest.lock") {
            match &result {
                Ok(true) => {
                    self.observer.latest_held.store(true, Ordering::SeqCst);
                    self.observer.note("lock-acquired", &self.path);
                }
                Ok(false) => self.observer.note("lock-busy", &self.path),
                Err(_) => self.observer.note("lock-error", &self.path),
            }
        }
        result
    }
    fn unlock(&self) {
        self.inner.unlock();
        if self.path.ends_with("/latest.lock") {
            self.observer.latest_held.store(false, Ordering::SeqCst);
            self.observer.note("lock-released", &self.path);
        }
    }
}

#[async_trait]
impl PrivateDirHandle for ObservedDir {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        self.inner.stat_child(name).await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.inner.sync().await
    }
    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        self.inner.children().await
    }
    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        Ok(match self.inner.open_or_create_child_dir(name, mode).await? {
            Opened::Created(dir) => Opened::Created(self.dir(name, dir)),
            Opened::Existing(dir) => Opened::Existing(self.dir(name, dir)),
        })
    }
    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(match self.inner.open_or_create_child_file(name, mode).await? {
            Opened::Created(file) => Opened::Created(self.file(name, file)),
            Opened::Existing(file) => Opened::Existing(self.file(name, file)),
        })
    }
    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        Ok(self.inner.open_child_dir(name).await?.map(|dir| self.dir(name, dir)))
    }
    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_child_file(name)
            .await?
            .map(|file| self.file(name, file)))
    }
    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_existing_child_file(name)
            .await?
            .map(|file| self.file(name, file)))
    }
    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_linked_child_file(name)
            .await?
            .map(|file| self.file(name, file)))
    }
    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        Ok(self
            .inner
            .open_existing_linked_child_file(name)
            .await?
            .map(|file| self.file(name, file)))
    }
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        let (name, file) = self.inner.create_temp_child(base, mode).await?;
        let wrapped = self.file_with_role(&name, base, file);
        Ok((name, wrapped))
    }
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child(from, to).await
    }
    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child_exclusive(from, to).await
    }
    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        match (into as &dyn Any).downcast_ref::<Self>() {
            Some(wrapped) => self.inner.rename_child_into(from, wrapped.inner.as_ref(), to).await,
            None => self.inner.rename_child_into(from, into, to).await,
        }
    }
    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child(name).await
    }
}
