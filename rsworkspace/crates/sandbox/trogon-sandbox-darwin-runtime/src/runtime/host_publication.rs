use super::*;
use crate::cpu_budget::CaptureBudget;

pub(crate) async fn existing(
    store: &Store,
    capture: &Capture,
    budget: &CaptureBudget,
) -> Result<Option<NativeSnapshotReceipt>> {
    if !budget.is_enforced() {
        let receipt = store.existing(capture)?;
        if receipt.is_some() {
            budget.check()?;
        }
        return Ok(receipt);
    }
    let (store, capture) = (store.clone(), capture.clone());
    budget
        .run(async move { tokio::task::spawn_blocking(move || store.existing(&capture)).await? })
        .await
}

pub(super) async fn publish(
    store: Store,
    capture: Capture,
    path: PathBuf,
    policy: ColdDiskSnapshots,
    budget: &CaptureBudget,
) -> Result<NativeSnapshotReceipt> {
    publish_after(store, capture, path, policy, budget, || {}).await
}

async fn publish_after<Completion: Send + 'static>(
    store: Store,
    capture: Capture,
    path: PathBuf,
    policy: ColdDiskSnapshots,
    budget: &CaptureBudget,
    after_publication: impl FnOnce() -> Completion + Send + 'static,
) -> Result<NativeSnapshotReceipt> {
    budget.check()?;
    if !budget.is_enforced() {
        return tokio::task::spawn_blocking(move || {
            let receipt = store.publish(capture, &path, policy);
            let cleanup = std::fs::remove_file(path);
            let receipt = receipt?;
            cleanup?;
            let _completion = after_publication();
            Ok(receipt)
        })
        .await?;
    }
    let (reply, receipt) = tokio::sync::oneshot::channel::<Result<NativeSnapshotReceipt>>();
    let (commit, decision) = std::sync::mpsc::sync_channel::<tokio::sync::oneshot::Sender<Result<()>>>(1);
    let _publisher = tokio::task::spawn_blocking(move || {
        let prepared: Result<_> = (|| {
            let publication = store.publish_owned(capture, &path, policy);
            let cleanup = std::fs::remove_file(path);
            let publication = publication?;
            cleanup?;
            Ok((publication, after_publication()))
        })();
        match prepared {
            Err(error) => {
                let _ = reply.send(Err(error));
            }
            Ok((publication, completion)) => {
                if reply.send(Ok(publication.receipt().clone())).is_err() {
                    drop(publication);
                    drop(completion);
                    return;
                }
                match decision.recv() {
                    Ok(acknowledge) => {
                        let committed = publication.commit().map(|_| ());
                        drop(completion);
                        let _ = acknowledge.send(committed);
                    }
                    Err(_) => {
                        drop(publication);
                        drop(completion);
                    }
                }
            }
        }
    });
    let receipt = budget
        .run(async { receipt.await.context("snapshot publisher ended before handoff")? })
        .await?;
    budget.check()?;
    let (acknowledge, confirmed) = tokio::sync::oneshot::channel::<Result<()>>();
    commit
        .send(acknowledge)
        .context("snapshot publisher lost its receipt handoff")?;
    budget
        .run(async {
            confirmed
                .await
                .context("snapshot publisher ended before commit confirmation")?
        })
        .await?;
    budget.check()?;
    Ok(receipt)
}

#[cfg(test)]
mod tests;
