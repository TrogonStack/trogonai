use super::*;
use crate::CpuStop;
use std::os::unix::fs::PermissionsExt;
use tokio::sync::{oneshot, watch};

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    capture: Capture,
    disk: PathBuf,
}
impl Fixture {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let store = Store::new(directory.path())?;
        let capture = Capture::new(
            &TenantId::new("owner")?,
            &WorkerId::new("worker")?,
            &LeaseId::new("lease"),
            "capture",
            "synthetic".into(),
        )?;
        let disk = directory.path().join("disk");
        std::fs::write(&disk, b"synthetic immutable snapshot")?;
        std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
        Ok(Self {
            _directory: directory,
            store,
            capture,
            disk,
        })
    }
    fn has_receipt(&self, expected: bool) -> Result<()> {
        ensure!(
            self.store.existing(&self.capture)?.is_some() == expected,
            "publication custody did not settle"
        );
        Ok(())
    }
    fn start(
        &self,
        budget: CaptureBudget,
    ) -> (
        tokio::task::JoinHandle<Result<NativeSnapshotReceipt>>,
        oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
        oneshot::Receiver<()>,
    ) {
        let (published, observed) = oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let (finished, settled) = oneshot::channel();
        let (store, capture, disk) = (self.store.clone(), self.capture.clone(), self.disk.clone());
        let task = tokio::spawn(async move {
            publish_after(store, capture, disk, ColdDiskSnapshots::default(), &budget, move || {
                let _ = published.send(());
                let _ = blocked.recv();
                Completion(Some(finished))
            })
            .await
        });
        (task, observed, release, settled)
    }
}

struct Completion(Option<oneshot::Sender<()>>);
impl Drop for Completion {
    fn drop(&mut self) {
        if let Some(finished) = self.0.take() {
            let _ = finished.send(());
        }
    }
}

#[tokio::test]
async fn cpu_stop_during_actual_publication_removes_only_the_new_unreturned_generation() -> Result<()> {
    let fixture = Fixture::new()?;
    let (outcome, receiver) = watch::channel(None);
    let (task, observed, release, settled) = fixture.start(CaptureBudget::new(Some(receiver)));
    observed.await?;
    ensure!(matches!(fixture.store.existing(&fixture.capture), Err(error)
        if error.downcast_ref::<crate::snapshot_custody::PublicationPendingError>().is_some()));
    outcome.send_replace(Some(CpuStop::Exhausted));
    release.send(())?;
    let error = task.await?.err().context("publication ignored CPU stop")?;
    ensure!(error.downcast_ref::<CpuStop>() == Some(&CpuStop::Exhausted));
    settled.await?;
    fixture.has_receipt(false)
}

#[tokio::test]
async fn cancelled_capture_reclaims_its_new_published_generation() -> Result<()> {
    let fixture = Fixture::new()?;
    let (_outcome, receiver) = watch::channel(None);
    let (task, observed, release, settled) = fixture.start(CaptureBudget::new(Some(receiver)));
    observed.await?;
    task.abort();
    let error = task.await.err().context("cancelled capture unexpectedly completed")?;
    ensure!(error.is_cancelled());
    release.send(())?;
    settled.await?;
    fixture.has_receipt(false)
}

#[tokio::test]
async fn preexisting_capture_survives_a_cancelled_duplicate_publication() -> Result<()> {
    let fixture = Fixture::new()?;
    let original = fixture
        .store
        .publish(fixture.capture.clone(), &fixture.disk, ColdDiskSnapshots::default())?;
    let (_outcome, receiver) = watch::channel(None);
    let (task, observed, release, settled) = fixture.start(CaptureBudget::new(Some(receiver)));
    observed.await?;
    task.abort();
    let error = task.await.err().context("cancelled capture unexpectedly completed")?;
    ensure!(error.is_cancelled());
    release.send(())?;
    settled.await?;
    ensure!(fixture.store.existing(&fixture.capture)? == Some(original));
    Ok(())
}

#[tokio::test]
async fn successful_receipt_handoff_survives_a_later_cpu_stop() -> Result<()> {
    let fixture = Fixture::new()?;
    let (outcome, receiver) = watch::channel(None);
    let budget = CaptureBudget::new(Some(receiver.clone()));
    let (task, observed, release, settled) = fixture.start(CaptureBudget::new(Some(receiver)));
    observed.await?;
    release.send(())?;
    let receipt = task.await??;
    ensure!(
        existing(&fixture.store, &fixture.capture, &budget).await? == Some(receipt.clone()),
        "successful handoff transiently refused its immediate cached retry"
    );
    settled.await?;
    outcome.send_replace(Some(CpuStop::Exhausted));
    ensure!(fixture.store.existing(&fixture.capture)? == Some(receipt));
    Ok(())
}

#[tokio::test]
async fn native_publication_keeps_its_successful_receipt_without_cpu_accounting() -> Result<()> {
    let fixture = Fixture::new()?;
    let receipt = publish(
        fixture.store.clone(),
        fixture.capture.clone(),
        fixture.disk.clone(),
        ColdDiskSnapshots::default(),
        &CaptureBudget::new(None),
    )
    .await?;
    ensure!(fixture.store.existing(&fixture.capture)? == Some(receipt));
    Ok(())
}

#[tokio::test]
async fn cancelled_first_publication_refuses_same_name_retry_until_settlement() -> Result<()> {
    let fixture = Fixture::new()?;
    let (_outcome, receiver) = watch::channel(None);
    let budget = CaptureBudget::new(Some(receiver));
    let (first_outcome, first_receiver) = watch::channel(None);
    let (task, observed, release, settled) = fixture.start(CaptureBudget::new(Some(first_receiver)));
    observed.await?;
    task.abort();
    let cancelled = task.await.err().context("first capture unexpectedly completed")?;
    ensure!(cancelled.is_cancelled());
    let existing_retry = existing(&fixture.store, &fixture.capture, &budget).await;
    let duplicate_retry =
        fixture
            .store
            .publish_owned(fixture.capture.clone(), &fixture.disk, ColdDiskSnapshots::default());
    release.send(())?;
    settled.await?;
    ensure!(
        matches!(existing_retry, Err(ref error) if error.downcast_ref::<crate::snapshot_custody::PublicationPendingError>().is_some()),
        "same-name retry returned a receipt which the cancelled publisher subsequently deleted"
    );
    ensure!(
        matches!(duplicate_retry, Err(ref error) if error.downcast_ref::<crate::snapshot_custody::PublicationPendingError>().is_some()),
        "duplicate publication exposed a generation before its receipt handoff"
    );
    fixture.has_receipt(false)?;
    drop(first_outcome);
    Ok(())
}

#[tokio::test]
async fn retry_after_cancelled_publication_settles_can_commit_a_fresh_generation() -> Result<()> {
    let fixture = Fixture::new()?;
    let (outcome, receiver) = watch::channel(None);
    let (task, observed, release, settled) = fixture.start(CaptureBudget::new(Some(receiver.clone())));
    observed.await?;
    let directory = std::fs::read_dir(fixture._directory.path().join("cold-snapshots"))?
        .next()
        .context("missing pending capture")??
        .path();
    let record: serde_json::Value = serde_json::from_reader(std::fs::File::open(directory.join("receipt.json"))?)?;
    let first: NativeSnapshotReceipt = serde_json::from_value(record["receipt"].clone())?;
    task.abort();
    let cancelled = task.await.err().context("first capture unexpectedly completed")?;
    ensure!(cancelled.is_cancelled());
    release.send(())?;
    settled.await?;
    fixture.has_receipt(false)?;
    std::fs::write(&fixture.disk, b"next immutable snapshot")?;
    std::fs::set_permissions(&fixture.disk, std::fs::Permissions::from_mode(0o400))?;
    let (retry, observed, release, settled) = fixture.start(CaptureBudget::new(Some(receiver)));
    observed.await?;
    release.send(())?;
    let receipt = retry.await??;
    settled.await?;
    ensure!(receipt.reference != first.reference);
    ensure!(fixture.store.existing(&fixture.capture)? == Some(receipt.clone()));
    outcome.send_replace(Some(CpuStop::Exhausted));
    ensure!(fixture.store.existing(&fixture.capture)? == Some(receipt));
    Ok(())
}

#[tokio::test]
async fn native_capture_keeps_its_original_visibility_during_publication() -> Result<()> {
    let fixture = Fixture::new()?;
    let (task, observed, release, settled) = fixture.start(CaptureBudget::new(None));
    observed.await?;
    let receipt = fixture
        .store
        .existing(&fixture.capture)?
        .context("native publication became pending")?;
    release.send(())?;
    ensure!(task.await?? == receipt);
    settled.await?;
    ensure!(fixture.store.existing(&fixture.capture)? == Some(receipt));
    Ok(())
}

struct CommitCompletion {
    reached: Option<oneshot::Sender<()>>,
    release: std::sync::mpsc::Receiver<()>,
    finished: Option<oneshot::Sender<()>>,
}
impl Drop for CommitCompletion {
    fn drop(&mut self) {
        if let Some(reached) = self.reached.take() {
            let _ = reached.send(());
        }
        let _ = self.release.recv();
        if let Some(finished) = self.finished.take() {
            let _ = finished.send(());
        }
    }
}

enum EndCapture {
    Cancel,
    CpuStop,
}
async fn ending_during_commit_confirmation_preserves_owned_custody(ending: EndCapture) -> Result<()> {
    let fixture = Fixture::new()?;
    let (outcome, receiver) = watch::channel(None);
    let (reached, waiting) = oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let (finished, settled) = oneshot::channel();
    let (store, capture, disk) = (fixture.store.clone(), fixture.capture.clone(), fixture.disk.clone());
    let task = tokio::spawn(async move {
        publish_after(
            store,
            capture,
            disk,
            ColdDiskSnapshots::default(),
            &CaptureBudget::new(Some(receiver)),
            move || CommitCompletion {
                reached: Some(reached),
                release: blocked,
                finished: Some(finished),
            },
        )
        .await
    });
    waiting.await?;
    let receipt = fixture
        .store
        .existing(&fixture.capture)?
        .context("committed capture disappeared")?;
    match ending {
        EndCapture::Cancel => task.abort(),
        EndCapture::CpuStop => {
            outcome.send_replace(Some(CpuStop::Exhausted));
        }
    }
    let result = task.await;
    release.send(())?;
    settled.await?;
    match ending {
        EndCapture::Cancel => ensure!(
            result.err().is_some_and(|error| error.is_cancelled()),
            "receipt returned before commit confirmation completed"
        ),
        EndCapture::CpuStop => {
            let error = result?
                .err()
                .context("receipt ignored CPU stop during commit confirmation")?;
            ensure!(error.downcast_ref::<CpuStop>() == Some(&CpuStop::Exhausted));
        }
    }
    ensure!(fixture.store.existing(&fixture.capture)? == Some(receipt.clone()));
    let restored = fixture._directory.path().join("restored");
    fixture.store.restore(
        &TenantId::new("owner")?,
        &WorkerId::new("worker")?,
        &receipt.reference,
        "synthetic",
        &restored,
    )?;
    ensure!(std::fs::read(restored)? == b"synthetic immutable snapshot");
    Ok(())
}

#[tokio::test]
async fn cancellation_during_commit_confirmation_retains_recoverable_owned_custody() -> Result<()> {
    ending_during_commit_confirmation_preserves_owned_custody(EndCapture::Cancel).await
}

#[tokio::test]
async fn cpu_stop_during_commit_confirmation_retains_recoverable_owned_custody() -> Result<()> {
    ending_during_commit_confirmation_preserves_owned_custody(EndCapture::CpuStop).await
}
