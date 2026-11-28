//! A private-state directory that counts what is read through it.
//!
//! A reader that promises to stay within a budget is only held to it if the
//! budget is measured, and timing on a test machine measures the machine. This
//! wraps any directory, so the same count holds over memory and over a real
//! disk: every file opened and every byte read under it, at any depth. It can
//! also run a caller's hook as a file is opened, which is how a test lands a
//! write in the middle of a walk, and it can hide which store an entry lives
//! in, for a host that cannot say.

use core::sync::atomic::{AtomicU64, Ordering};
use std::any::Any;
use std::fmt;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::{HostFailure, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, Stat};

/// How many files were opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct FilesOpened(pub u64);

/// How many bytes were read back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct BytesRead(pub u64);

/// Everything read through one wrapped directory so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReadTally {
    /// Files opened, for reading or writing.
    pub opened: FilesOpened,
    /// Bytes handed back by reads.
    pub read: BytesRead,
}

/// Where under the wrapped directory a file was opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedPath(String);

impl OpenedPath {
    /// The path, as names joined with `/`, relative to the wrapped directory.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn child(&self, name: &LeafName) -> Self {
        if self.0.is_empty() {
            Self(name.as_str().to_owned())
        } else {
            Self(format!("{}/{}", self.0, name.as_str()))
        }
    }
}

type OpenHook = Box<dyn FnMut(&OpenedPath) + Send>;

struct Shared {
    opened: AtomicU64,
    read: AtomicU64,
    hide_device: bool,
    on_open: Mutex<Option<OpenHook>>,
}

impl Shared {
    fn opening(&self, path: &OpenedPath) {
        self.opened.fetch_add(1, Ordering::Relaxed);
        let mut hook = self.on_open.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hook) = hook.as_mut() {
            hook(path);
        }
    }

    fn stat(&self, mut stat: Stat) -> Stat {
        if self.hide_device {
            stat.device = 0;
        }
        stat
    }
}

/// A directory that counts what is read through it and anything opened under it.
pub struct CountingPrivateDir {
    inner: Arc<dyn PrivateDirHandle>,
    shared: Arc<Shared>,
    path: OpenedPath,
}

impl fmt::Debug for CountingPrivateDir {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CountingPrivateDir")
            .field("path", &self.path)
            .field("tally", &self.tally())
            .finish_non_exhaustive()
    }
}

impl CountingPrivateDir {
    /// Wraps `inner`, counting from zero.
    #[must_use]
    pub fn wrap(inner: Arc<dyn PrivateDirHandle>) -> Arc<Self> {
        Self::build(inner, false)
    }

    /// Wraps `inner` and answers every stat as if the host could not say which
    /// store an entry lives in.
    #[must_use]
    pub fn wrap_without_device(inner: Arc<dyn PrivateDirHandle>) -> Arc<Self> {
        Self::build(inner, true)
    }

    fn build(inner: Arc<dyn PrivateDirHandle>, hide_device: bool) -> Arc<Self> {
        Arc::new(Self {
            inner,
            shared: Arc::new(Shared {
                opened: AtomicU64::new(0),
                read: AtomicU64::new(0),
                hide_device,
                on_open: Mutex::new(None),
            }),
            path: OpenedPath(String::new()),
        })
    }

    /// What has been read through this directory and everything under it.
    #[must_use]
    pub fn tally(&self) -> ReadTally {
        ReadTally {
            opened: FilesOpened(self.shared.opened.load(Ordering::Relaxed)),
            read: BytesRead(self.shared.read.load(Ordering::Relaxed)),
        }
    }

    /// Starts counting again from zero.
    pub fn reset(&self) {
        self.shared.opened.store(0, Ordering::Relaxed);
        self.shared.read.store(0, Ordering::Relaxed);
    }

    /// Runs `hook` just before each file under this directory is opened.
    ///
    /// The hook must not open anything through this directory itself.
    pub fn on_open(&self, hook: impl FnMut(&OpenedPath) + Send + 'static) {
        *self
            .shared
            .on_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    fn child_dir(&self, name: &LeafName, inner: Arc<dyn PrivateDirHandle>) -> Arc<dyn PrivateDirHandle> {
        Arc::new(Self {
            inner,
            shared: Arc::clone(&self.shared),
            path: self.path.child(name),
        })
    }

    fn child_file(&self, inner: Box<dyn PrivateFileHandle>) -> Box<dyn PrivateFileHandle> {
        Box::new(CountingFile {
            inner,
            shared: Arc::clone(&self.shared),
        })
    }

    fn opened_file(
        &self,
        opened: Result<Option<Box<dyn PrivateFileHandle>>, HostFailure>,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        Ok(opened?.map(|file| self.child_file(file)))
    }

    fn before_open(&self, name: &LeafName) {
        self.shared.opening(&self.path.child(name));
    }
}

struct CountingFile {
    inner: Box<dyn PrivateFileHandle>,
    shared: Arc<Shared>,
}

impl CountingFile {
    fn counted(&self, bytes: Vec<u8>) -> Vec<u8> {
        self.shared.read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        bytes
    }
}

#[async_trait]
impl PrivateFileHandle for CountingFile {
    async fn stat(&self) -> Result<Stat, HostFailure> {
        Ok(self.shared.stat(self.inner.stat().await?))
    }

    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailure> {
        self.inner.set_permissions(mode).await
    }

    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailure> {
        Ok(self.counted(self.inner.read_all(limit).await?))
    }

    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailure> {
        Ok(self.counted(self.inner.read_range(offset, len).await?))
    }

    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailure> {
        self.inner.write_all(bytes).await
    }

    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailure> {
        self.inner.write_at(offset, bytes).await
    }

    async fn set_length(&mut self, length: u64) -> Result<(), HostFailure> {
        self.inner.set_length(length).await
    }

    async fn sync(&self) -> Result<(), HostFailure> {
        self.inner.sync().await
    }

    async fn try_lock(&self) -> Result<bool, HostFailure> {
        self.inner.try_lock().await
    }

    fn unlock(&self) {
        self.inner.unlock();
    }
}

#[async_trait]
impl PrivateDirHandle for CountingPrivateDir {
    async fn stat(&self) -> Result<Stat, HostFailure> {
        Ok(self.shared.stat(self.inner.stat().await?))
    }

    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailure> {
        Ok(self.inner.stat_child(name).await?.map(|stat| self.shared.stat(stat)))
    }

    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailure> {
        self.inner.set_permissions(mode).await
    }

    async fn sync(&self) -> Result<(), HostFailure> {
        self.inner.sync().await
    }

    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailure> {
        Ok(match self.inner.open_or_create_child_dir(name, mode).await? {
            Opened::Existing(dir) => Opened::Existing(self.child_dir(name, dir)),
            Opened::Created(dir) => Opened::Created(self.child_dir(name, dir)),
        })
    }

    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.before_open(name);
        Ok(match self.inner.open_or_create_child_file(name, mode).await? {
            Opened::Existing(file) => Opened::Existing(self.child_file(file)),
            Opened::Created(file) => Opened::Created(self.child_file(file)),
        })
    }

    async fn children(&self) -> Result<Vec<LeafName>, HostFailure> {
        self.inner.children().await
    }

    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailure> {
        Ok(self
            .inner
            .open_child_dir(name)
            .await?
            .map(|dir| self.child_dir(name, dir)))
    }

    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.before_open(name);
        let opened = self.inner.open_child_file(name).await;
        self.opened_file(opened)
    }

    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.before_open(name);
        let opened = self.inner.open_existing_child_file(name).await;
        self.opened_file(opened)
    }

    async fn open_linked_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.before_open(name);
        let opened = self.inner.open_linked_child_file(name).await;
        self.opened_file(opened)
    }

    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure> {
        self.before_open(name);
        let opened = self.inner.open_existing_linked_child_file(name).await;
        self.opened_file(opened)
    }

    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailure> {
        self.before_open(base);
        let (name, file) = self.inner.create_temp_child(base, mode).await?;
        Ok((name, self.child_file(file)))
    }

    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailure> {
        self.inner.rename_child(from, to).await
    }

    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailure> {
        self.inner.rename_child_exclusive(from, to).await
    }

    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailure> {
        match (into as &dyn Any).downcast_ref::<Self>() {
            Some(wrapped) => self.inner.rename_child_into(from, wrapped.inner.as_ref(), to).await,
            None => self.inner.rename_child_into(from, into, to).await,
        }
    }

    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailure> {
        self.inner.remove_child(name).await
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use super::super::memory::MemoryPrivateDir;
    use super::*;

    fn leaf(name: &str) -> LeafName {
        LeafName::new(name).expect("a leaf name")
    }

    #[test]
    fn every_byte_read_at_any_depth_is_counted() {
        let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        root.put_dir("a", Mode::PRIVATE_DIR)
            .put_file("b.json", b"0123456789".to_vec(), Mode::PRIVATE_FILE);
        let counting = CountingPrivateDir::wrap(root);

        let dir = block_on(counting.open_child_dir(&leaf("a")))
            .expect("opens")
            .expect("is there");
        let file = block_on(dir.open_child_file(&leaf("b.json")))
            .expect("opens")
            .expect("is there");
        block_on(file.read_range(2, 3)).expect("reads");
        block_on(file.read_all(64)).expect("reads");

        assert_eq!(
            counting.tally(),
            ReadTally {
                opened: FilesOpened(1),
                read: BytesRead(13),
            }
        );
    }

    #[test]
    fn the_hook_sees_where_each_file_is_opened() {
        let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        root.put_dir("a", Mode::PRIVATE_DIR)
            .put_file("b.json", Vec::new(), Mode::PRIVATE_FILE);
        let counting = CountingPrivateDir::wrap(root);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        counting.on_open(move |path| sink.lock().expect("a lock").push(path.clone()));

        let dir = block_on(counting.open_child_dir(&leaf("a")))
            .expect("opens")
            .expect("is there");
        block_on(dir.open_child_file(&leaf("b.json"))).expect("opens");

        assert_eq!(*seen.lock().expect("a lock"), vec![OpenedPath("a/b.json".to_owned())]);
    }

    #[test]
    fn a_hidden_device_reads_as_zero_everywhere() {
        let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        root.put_file("b.json", Vec::new(), Mode::PRIVATE_FILE);
        let counting = CountingPrivateDir::wrap_without_device(root);

        let child = block_on(counting.stat_child(&leaf("b.json")))
            .expect("stats")
            .expect("is there");

        assert_eq!(child.device, 0);
        assert_eq!(block_on(counting.stat()).expect("stats").device, 0);
    }

    #[test]
    fn a_move_between_two_wrapped_directories_reaches_the_host() {
        let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        root.put_dir("from", Mode::PRIVATE_DIR)
            .put_file("x", b"x".to_vec(), Mode::PRIVATE_FILE);
        root.put_dir("to", Mode::PRIVATE_DIR);
        let counting = CountingPrivateDir::wrap(root.clone());
        let from = block_on(counting.open_child_dir(&leaf("from")))
            .expect("opens")
            .expect("is there");
        let to = block_on(counting.open_child_dir(&leaf("to")))
            .expect("opens")
            .expect("is there");

        block_on(from.rename_child_into(&leaf("x"), to.as_ref(), &leaf("y"))).expect("moves");

        assert_eq!(root.dir("to").expect("is there").read("y"), Some(b"x".to_vec()));
    }
}
