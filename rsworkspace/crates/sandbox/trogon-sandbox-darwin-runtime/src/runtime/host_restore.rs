use super::*;
use crate::preflight::Backend;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

pub(crate) struct Restore {
    store: Store,
    tenant: TenantId,
    worker: WorkerId,
    reference: NativeSnapshotRef,
    compatibility: String,
}

impl Restore {
    pub(crate) fn new(
        store: &Store,
        tenant: &TenantId,
        worker: &WorkerId,
        reference: &NativeSnapshotRef,
        compatibility: &str,
    ) -> Self {
        Self {
            store: store.clone(),
            tenant: tenant.clone(),
            worker: worker.clone(),
            reference: reference.clone(),
            compatibility: compatibility.into(),
        }
    }

    pub(crate) async fn prepare(
        self,
        backend: Backend,
        directory: TempDir,
        lock: File,
        stop: &CancellationToken,
    ) -> Result<(TempDir, File)> {
        let owner = RestoreDirectory {
            directory: Some(directory),
            lock: Some(lock),
        };
        ensure!(!stop.is_cancelled(), "guest allocation cancelled");
        let owner = if matches!(backend, Backend::Wasmtime) {
            tokio::select! {
                biased;
                () = stop.cancelled() => bail!("guest allocation cancelled"),
                result = tokio::task::spawn_blocking(move || self.restore(owner)) => result??,
            }
        } else {
            self.restore(owner)?
        };
        ensure!(!stop.is_cancelled(), "guest allocation cancelled");
        owner.into_parts()
    }

    fn restore(self, owner: RestoreDirectory) -> Result<RestoreDirectory> {
        self.store.restore(
            &self.tenant,
            &self.worker,
            &self.reference,
            &self.compatibility,
            &owner
                .directory
                .as_ref()
                .context("restore directory missing")?
                .path()
                .join("restore.img"),
        )?;
        Ok(owner)
    }
}

struct RestoreDirectory {
    directory: Option<TempDir>,
    lock: Option<File>,
}

impl RestoreDirectory {
    fn into_parts(mut self) -> Result<(TempDir, File)> {
        Ok((
            self.directory.take().context("restore directory missing")?,
            self.lock.take().context("restore owner lock missing")?,
        ))
    }
}

impl Drop for RestoreDirectory {
    fn drop(&mut self) {
        // An abandoned blocking restore retains its lock until destination cleanup finishes.
        if let Some(directory) = self.directory.take() {
            let _ = directory.close();
        }
    }
}
