use super::*;
use crate::{state_cache::StateCache, tasks::vercel_batch::test_hook::CHUNK_EVOLUTIONS, test_support::Server};
use trogonai_board_threads_proto::threads::v1::TaskBatchItem;

const BOARD: &str = "brd_01jd0000000000000000000000";

struct Started {
    _server: Server,
    store: Store,
    subject: String,
    attempt: TaskBatchReservationAttempt,
    manifest: TaskBatchManifest,
}

/// Starts an attempt the way admission does: the reservation names the threads, not the plan.
async fn started(id: &str, items: Vec<TaskBatchItem>) -> anyhow::Result<Started> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let subject = super::super::receipt_subject(BOARD, "planner", Some(id))?;
    let manifest = TaskBatchManifest {
        channel: "dev".into(),
        request: id.into(),
        thread_ids: items.iter().map(|item| item.thread_id.clone()).collect(),
        items,
        reservation_attempt_id: Some(id.into()),
        ..Default::default()
    };
    let attempt = TaskBatchReservationAttempt {
        attempt_id: id.into(),
        manifest: TaskBatchManifest {
            items: Vec::new(),
            plan_digest: Some(vec![0; 32]),
            ..manifest.clone()
        }
        .into(),
        ..Default::default()
    };
    store.start_batch_attempt(BOARD, &subject, &attempt).await?;
    Ok(Started {
        _server: server,
        store,
        subject,
        attempt,
        manifest,
    })
}

fn chunk(id: &str, index: u32) -> AdmissionEvent {
    AdmissionEvent::Chunk(BatchItemPlanChunkRecorded {
        attempt_id: id.into(),
        index,
        plan_fragment: vec![u8::try_from(index).unwrap_or(u8::MAX); 8],
    })
}

#[tokio::test]
async fn chunked_plan_reads_each_chunk_once() -> anyhow::Result<()> {
    let items = (0..6)
        .map(|i| TaskBatchItem {
            thread_id: format!("thr_01jd00000000000000000000{i:02}"),
            request_key: "x".repeat(400 * 1024),
            actor: "planner".into(),
            ..Default::default()
        })
        .collect();
    let Started {
        _server,
        store,
        subject,
        manifest,
        ..
    } = started("large", items).await?;
    let evolutions = CHUNK_EVOLUTIONS
        .scope(std::cell::Cell::new(0), async {
            store.accept_batch_manifest(BOARD, &subject, &manifest).await?;
            anyhow::Ok(CHUNK_EVOLUTIONS.with(std::cell::Cell::get))
        })
        .await?;
    let accepted = store
        .batch_decision(&subject)
        .await?
        .context("accepted batch")?
        .manifest;
    let chunks = usize::try_from(accepted.chunk_count.context("chunked plan")?)?;
    assert!(chunks >= 4, "plan fit in {chunks} chunks");
    assert_eq!(
        evolutions, chunks,
        "folded {evolutions} chunk records for {chunks} chunks"
    );
    Ok(())
}

#[tokio::test]
async fn a_concurrent_writer_is_seen_by_the_next_cached_chunk() -> anyhow::Result<()> {
    let Started {
        _server,
        store,
        subject,
        attempt,
        ..
    } = started("shared", Vec::new()).await?;
    let verified = StateCache::default();
    let other = StateCache::default();
    store
        .record_batch_event(BOARD, &subject, chunk("shared", 0), None, None, &verified)
        .await?;
    store
        .record_batch_event(BOARD, &subject, chunk("shared", 1), None, None, &other)
        .await?;
    store
        .record_batch_event(BOARD, &subject, chunk("shared", 2), None, None, &verified)
        .await?;
    store
        .record_batch_attempt(BOARD, &subject, AdmissionEvent::Cancelled(attempt), None)
        .await?;
    let error = store
        .record_batch_event(BOARD, &subject, chunk("shared", 3), None, None, &verified)
        .await
        .err()
        .context("chunk after cancellation was recorded")?;
    assert!(matches!(
        error.downcast_ref::<BatchAdmissionError>(),
        Some(BatchAdmissionError::Cancelled)
    ));
    Ok(())
}
