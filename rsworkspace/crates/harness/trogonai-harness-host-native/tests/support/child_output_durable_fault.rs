use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use trogonai_harness_host::private_state::{
    HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, Stat,
};
#[derive(Default)]
pub struct SyncFaults {
    pub failures: AtomicUsize,
    pub syncs: AtomicUsize,
    pub renames: AtomicUsize,
}

pub struct FaultyDirectory {
    pub inner: Arc<dyn PrivateDirHandle>,
    pub faults: Arc<SyncFaults>,
}

#[async_trait::async_trait]
impl PrivateDirHandle for FaultyDirectory {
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
        self.faults.syncs.fetch_add(1, Ordering::SeqCst);
        self.inner.sync().await?;
        if self.faults.failures.load(Ordering::SeqCst) != 0 && self.faults.renames.load(Ordering::SeqCst) != 0 {
            return Err(HostFailureError::Other("actual native publication ACK withheld".into()));
        }
        Ok(())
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
        self.inner.rename_child(from, to).await?;
        self.faults.renames.fetch_add(1, Ordering::SeqCst);
        Ok(())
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
        self.inner.rename_child_into(from, into, to).await
    }

    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child(name).await
    }
}
