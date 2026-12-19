//! The directory a session is built in before it is published.
//!
//! Until the publish rename nothing reads a staging directory except to remove it: a start that
//! dies leaves garbage that `doctor` sweeps, whatever of it reached storage. So the names written
//! into it only have to be durable by the time the rename makes them a session. Each directory
//! sync asked of it before then is put off, and [`StagedDir::sync_before_publish`] makes one sync
//! that covers them all. File contents are flushed as before; only the directory's names wait.
//!
//! The handle stays the session's after publish, so from then on every sync goes through.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::{
    HostFailureError, LeafName, Opened, PrivateDirHandle, PrivateFileHandle, Stat,
};

pub(super) struct StagedDir {
    inner: Arc<dyn PrivateDirHandle>,
    staging: AtomicBool,
}

impl StagedDir {
    pub(super) fn wrap(inner: Arc<dyn PrivateDirHandle>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            staging: AtomicBool::new(true),
        })
    }

    /// The one sync that makes every name written while staging durable, after which syncs go
    /// through again.
    pub(super) async fn sync_before_publish(&self) -> Result<(), HostFailureError> {
        self.staging.store(false, Ordering::Release);
        self.inner.sync().await
    }

    /// The handle a rename into this directory has to be given, since the host only renames
    /// between its own directories.
    fn unwrap(dir: &dyn PrivateDirHandle) -> &dyn PrivateDirHandle {
        match (dir as &dyn std::any::Any).downcast_ref::<Self>() {
            Some(staged) => staged.inner.as_ref(),
            None => dir,
        }
    }
}

#[async_trait]
impl PrivateDirHandle for StagedDir {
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
        if self.staging.load(Ordering::Acquire) {
            return Ok(());
        }
        self.inner.sync().await
    }

    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.inner.open_or_create_child_dir(name, mode).await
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
        self.inner.open_child_dir(name).await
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
        self.inner.rename_child_into(from, Self::unwrap(into), to).await
    }

    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child(name).await
    }
}
