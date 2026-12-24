use super::*;
use crate::preflight::Backend;
use crate::runtime::host_restore::Restore;
use fs2::FileExt;
use std::future::{Future, poll_fn};
use std::sync::mpsc;
use std::task::Poll;
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct Fixture {
    root: TempDir,
    store: Store,
    capture: Capture,
    receipt: NativeSnapshotReceipt,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let store = Store::new(root.path())?;
        let disk = root.path().join("disk.img");
        std::fs::write(&disk, b"retained restore bytes")?;
        std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
        let capture = Capture::new(
            &TenantId::new("restore-tenant")?,
            &WorkerId::new("restore-worker")?,
            &LeaseId::new("restore-lease"),
            "capture",
            "matching".into(),
        )?;
        let receipt = store.publish(capture.clone(), &disk, ColdDiskSnapshots::default())?;
        Ok(Self {
            root,
            store,
            capture,
            receipt,
        })
    }

    fn restore(&self) -> Restore {
        Restore::new(
            &self.store,
            &self.capture.tenant,
            &self.capture.worker,
            &self.receipt.reference,
            &self.capture.compatibility,
        )
    }

    fn directory(&self) -> Result<(TempDir, File)> {
        let directory = tempfile::Builder::new()
            .prefix("restore-")
            .tempdir_in(self.root.path())?;
        let lock = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(directory.path().join("owner.lock"))?;
        FileExt::lock_shared(&lock)?;
        Ok((directory, lock))
    }
}

fn matching_restore(backend: Backend) -> Result<()> {
    let fixture = Fixture::new()?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (directory, lock) = fixture.directory()?;
    let original = directory.path().to_path_buf();
    let stop = CancellationToken::new();
    let (directory, lock) = runtime.block_on(fixture.restore().prepare(backend, directory, lock, &stop))?;
    ensure!(directory.path() == original, "restore returned a different directory");
    ensure!(
        std::fs::read(directory.path().join("restore.img"))? == b"retained restore bytes",
        "restore bytes changed"
    );
    let observer = OpenOptions::new()
        .read(true)
        .open(directory.path().join("owner.lock"))?;
    ensure!(
        FileExt::try_lock_exclusive(&observer).is_err(),
        "restore released owner lock"
    );
    directory.close()?;
    drop(lock);
    ensure!(
        fixture.store.existing(&fixture.capture)?.is_some(),
        "restore changed source custody"
    );
    fixture.root.close()?;
    Ok(())
}

#[test]
fn wasm_restore_returns_the_matching_disk_and_owner_lock() -> Result<()> {
    matching_restore(Backend::Wasmtime)
}

#[test]
fn native_restore_preserves_the_matching_disk_and_owner_lock() -> Result<()> {
    matching_restore(Backend::AppleVirtualization)
}

#[derive(Clone, Copy)]
enum Abandon {
    Cancel,
    Drop,
}

fn abandon_during_gate(abandon: Abandon) -> Result<()> {
    let fixture = Fixture::new()?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (directory, lock) = fixture.directory()?;
    let path = directory.path().to_path_buf();
    let observer = OpenOptions::new().read(true).open(path.join("owner.lock"))?;
    let (held, ready) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let store = fixture.store.clone();
    let holder = std::thread::spawn(move || -> Result<()> {
        let _guard = store
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("fixture gate poisoned"))?;
        held.send(())?;
        released.recv_timeout(Duration::from_secs(10))?;
        Ok(())
    });
    let result: Result<()> = (|| {
        ready.recv_timeout(Duration::from_secs(2))?;
        runtime.block_on(async {
            let stop = CancellationToken::new();
            let mut preparation = Box::pin(fixture.restore().prepare(Backend::Wasmtime, directory, lock, &stop));
            poll_fn(|cx| match preparation.as_mut().poll(cx) {
                Poll::Pending => Poll::Ready(Ok(())),
                Poll::Ready(_) => Poll::Ready(Err(anyhow::anyhow!("restore did not wait asynchronously on gate"))),
            })
            .await?;
            match abandon {
                Abandon::Cancel => {
                    stop.cancel();
                    let canceled = tokio::time::timeout(Duration::from_secs(1), preparation).await?;
                    ensure!(canceled.is_err(), "canceled restore returned ownership");
                }
                Abandon::Drop => drop(preparation),
            }
            ensure!(
                path.is_dir(),
                "abandoned restore removed directory before store I/O completed"
            );
            ensure!(
                FileExt::try_lock_exclusive(&observer).is_err(),
                "abandoned restore released owner lock during I/O"
            );
            Ok(())
        })
    })();
    let released = release.send(());
    let joined = holder
        .join()
        .map_err(|_| anyhow::anyhow!("fixture gate holder panicked"))?;
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if FileExt::try_lock_exclusive(&observer).is_ok() {
                    ensure!(
                        !path.exists(),
                        "abandoned restore released owner lock before directory cleanup"
                    );
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
    })??;
    ensure!(
        fixture.store.existing(&fixture.capture)?.is_some(),
        "abandoned restore changed source custody"
    );
    fixture.root.close()?;
    released?;
    joined?;
    result
}

#[test]
fn cancellation_during_wasm_restore_retains_ownership_until_disk_io_finishes() -> Result<()> {
    abandon_during_gate(Abandon::Cancel)
}

#[test]
fn dropped_wasm_restore_retains_ownership_until_disk_io_finishes() -> Result<()> {
    abandon_during_gate(Abandon::Drop)
}

#[test]
fn pre_canceled_wasm_restore_cleans_directory_before_releasing_owner_lock() -> Result<()> {
    let fixture = Fixture::new()?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (directory, lock) = fixture.directory()?;
    let path = directory.path().to_path_buf();
    for index in 0..8192 {
        File::create(path.join(format!("cleanup-{index}")))?;
    }
    let observer = OpenOptions::new().read(true).open(path.join("owner.lock"))?;
    let (ready, observing) = mpsc::channel();
    let observed_path = path.clone();
    let observer = std::thread::spawn(move || -> Result<bool> {
        ready.send(())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if FileExt::try_lock_exclusive(&observer).is_ok() {
                return Ok(observed_path.exists());
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "pre-cancel owner lock never released"
            );
            std::thread::yield_now();
        }
    });
    let stop = CancellationToken::new();
    stop.cancel();
    let ready = observing.recv_timeout(Duration::from_secs(2));
    let result = runtime.block_on(fixture.restore().prepare(Backend::Wasmtime, directory, lock, &stop));
    let directory_present_when_unlocked = observer
        .join()
        .map_err(|_| anyhow::anyhow!("pre-cancel observer panicked"))??;
    let directory_present_after_return = path.exists();
    fixture.root.close()?;
    ready?;
    ensure!(result.is_err(), "pre-canceled restore returned success");
    ensure!(
        !directory_present_after_return,
        "pre-canceled restore left its directory"
    );
    ensure!(
        !directory_present_when_unlocked,
        "pre-canceled restore released owner lock before directory cleanup"
    );
    Ok(())
}
