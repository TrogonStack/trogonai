//! A [`PrivateDirHandle`] wrapper for tests that need to watch, pause or
//! fail filesystem work inside one part of a profile tree while the rest of
//! it behaves normally.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use async_trait::async_trait;
use futures_util::task::AtomicWaker;
use trogonai_harness_host::private_state::{
    HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, Stat,
};

/// Holds a rename to one leaf name until the test lets it through.
#[derive(Default)]
pub(crate) struct Gate {
    leaf: Mutex<Option<LeafName>>,
    reached: AtomicBool,
    released: AtomicBool,
    waker: AtomicWaker,
}

impl Gate {
    pub(crate) fn hold(&self, leaf: LeafName) {
        *self.leaf.lock().expect("an unpoisoned gate") = Some(leaf);
    }

    pub(crate) fn reached(&self) -> bool {
        self.reached.load(Ordering::SeqCst)
    }

    pub(crate) fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.waker.wake();
    }

    fn holds(&self, leaf: &LeafName) -> bool {
        self.leaf
            .lock()
            .expect("an unpoisoned gate")
            .as_ref()
            .is_some_and(|held| held == leaf)
    }

    async fn pass(&self) {
        self.reached.store(true, Ordering::SeqCst);
        std::future::poll_fn(|cx| {
            if self.released.load(Ordering::SeqCst) {
                return Poll::Ready(());
            }
            self.waker.register(cx.waker());
            if self.released.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

/// What every [`ObservedDir`] in one tree shares.
#[derive(Default)]
pub(crate) struct Probe {
    opened: Mutex<Vec<String>>,
    failing_renames_under: Mutex<Option<String>>,
    pub(crate) gate: Gate,
}

impl Probe {
    /// Every directory path opened through the tree so far, in order.
    pub(crate) fn opened(&self) -> Vec<String> {
        self.opened.lock().expect("an unpoisoned probe").clone()
    }

    pub(crate) fn forget_opened(&self) {
        self.opened.lock().expect("an unpoisoned probe").clear();
    }

    /// Refuses every rename inside a directory whose path starts with
    /// `prefix`, the way a full or read-only disk would.
    pub(crate) fn fail_renames_under(&self, prefix: &str) {
        *self.failing_renames_under.lock().expect("an unpoisoned probe") = Some(prefix.to_owned());
    }

    pub(crate) fn heal(&self) {
        *self.failing_renames_under.lock().expect("an unpoisoned probe") = None;
    }

    fn refuses_rename_in(&self, path: &str) -> bool {
        self.failing_renames_under
            .lock()
            .expect("an unpoisoned probe")
            .as_deref()
            .is_some_and(|prefix| path.starts_with(prefix))
    }
}

pub(crate) struct ObservedDir {
    inner: Arc<dyn PrivateDirHandle>,
    path: String,
    probe: Arc<Probe>,
}

impl ObservedDir {
    pub(crate) fn root(inner: Arc<dyn PrivateDirHandle>, path: &str, probe: Arc<Probe>) -> Arc<dyn PrivateDirHandle> {
        Arc::new(Self {
            inner,
            path: path.to_owned(),
            probe,
        })
    }

    fn child(&self, inner: Arc<dyn PrivateDirHandle>, name: &LeafName) -> Arc<dyn PrivateDirHandle> {
        let path = format!("{}/{}", self.path, name.as_str());
        self.probe
            .opened
            .lock()
            .expect("an unpoisoned probe")
            .push(path.clone());
        Arc::new(Self {
            inner,
            path,
            probe: Arc::clone(&self.probe),
        })
    }

    async fn before_rename(&self, to: &LeafName) -> Result<(), HostFailureError> {
        if self.probe.refuses_rename_in(&self.path) {
            return Err(HostFailureError::Other("rename refused".to_owned()));
        }
        if self.probe.gate.holds(to) {
            self.probe.gate.pass().await;
        }
        Ok(())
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

    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        Ok(match self.inner.open_or_create_child_dir(name, mode).await? {
            Opened::Existing(dir) => Opened::Existing(self.child(dir, name)),
            Opened::Created(dir) => Opened::Created(self.child(dir, name)),
        })
    }

    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_or_create_child_file(name, mode).await
    }

    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        self.inner.children().await
    }

    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        Ok(self.inner.open_child_dir(name).await?.map(|dir| self.child(dir, name)))
    }

    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_child_file(name).await
    }

    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_existing_child_file(name).await
    }

    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_linked_child_file(name).await
    }

    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_existing_linked_child_file(name).await
    }

    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        self.inner.create_temp_child(base, mode).await
    }

    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.before_rename(to).await?;
        self.inner.rename_child(from, to).await
    }

    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.before_rename(to).await?;
        self.inner.rename_child_exclusive(from, to).await
    }

    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        self.before_rename(to).await?;
        let target = (into as &dyn Any)
            .downcast_ref::<Self>()
            .map_or(into, |observed| observed.inner.as_ref());
        self.inner.rename_child_into(from, target, to).await
    }

    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child(name).await
    }
}
