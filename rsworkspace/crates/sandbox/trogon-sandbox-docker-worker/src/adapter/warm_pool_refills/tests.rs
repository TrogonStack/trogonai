use std::time::Duration;

use super::*;

fn digest(fill: char) -> Result<Digest, Box<dyn std::error::Error>> {
    Ok(Digest::new(format!("sha256:{}", fill.to_string().repeat(64)))?)
}

fn request(digest: &Digest, memory_mib: u32) -> RefillRequest {
    RefillRequest {
        reference: OciArtifactRef {
            registry: "registry.test".into(),
            repository: "snapshots".into(),
            digest: digest.clone(),
            artifact_type: trogon_sandbox_contract::ArtifactType::SandboxRootfsV1,
        },
        memory_mib,
        cpu: 1.0,
    }
}

#[tokio::test]
async fn a_request_made_before_waiting_is_returned() -> Result<(), Box<dyn std::error::Error>> {
    let queue = RefillQueue::default();
    let a = digest('a')?;
    queue.request(a.clone(), request(&a, 256));
    let batch = tokio::time::timeout(Duration::from_secs(1), queue.next_batch()).await?;
    assert_eq!(batch, vec![(a.clone(), request(&a, 256))]);
    Ok(())
}

#[tokio::test]
async fn requests_for_one_digest_merge_into_the_latest() -> Result<(), Box<dyn std::error::Error>> {
    let queue = RefillQueue::default();
    let a = digest('a')?;
    let b = digest('b')?;
    queue.request(a.clone(), request(&a, 256));
    queue.request(b.clone(), request(&b, 512));
    queue.request(a.clone(), request(&a, 1024));
    let mut batch = tokio::time::timeout(Duration::from_secs(1), queue.next_batch()).await?;
    batch.sort_by(|x, y| x.0.as_str().cmp(y.0.as_str()));
    assert_eq!(
        batch,
        vec![(a.clone(), request(&a, 1024)), (b.clone(), request(&b, 512))]
    );
    Ok(())
}

#[tokio::test]
async fn waiting_with_nothing_pending_blocks_until_a_request() -> Result<(), Box<dyn std::error::Error>> {
    let queue = std::sync::Arc::new(RefillQueue::default());
    let waiter = tokio::spawn({
        let queue = std::sync::Arc::clone(&queue);
        async move { queue.next_batch().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiter.is_finished());
    let a = digest('a')?;
    queue.request(a.clone(), request(&a, 256));
    let batch = tokio::time::timeout(Duration::from_secs(1), waiter).await??;
    assert_eq!(batch.len(), 1);
    Ok(())
}
