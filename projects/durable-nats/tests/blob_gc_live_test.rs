use durable_nats::blob_gc::{reclaim, sweep_batch, ReceiptScan, Reclaim};
use durable_nats::state_blob::{
    chunk_key, encode_manifest, encode_receipt, receipt_key, BlobKv, BlobManifest,
    GenerationReceipt, NatsBlobKv, ReceiptPhase,
};
use durable_nats::store::kv_key;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

async fn broker() -> anyhow::Result<(
    testcontainers::ContainerAsync<GenericImage>,
    async_nats::jetstream::kv::Store,
)> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc = {
        let __nats_address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let kv = durable_nats::stream::ensure_kv(&async_nats::jetstream::new(nc)).await?;
    Ok((container, kv))
}

fn receipt(generation: u128, phase: ReceiptPhase) -> GenerationReceipt {
    GenerationReceipt {
        origin: "origin".into(),
        root_key: kv_key("origin"),
        expected_revision: 0,
        generation: format!("{generation:032x}"),
        chunks: 2,
        created_at: 1_000,
        phase,
    }
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn real_receipt_scan_is_filtered_and_retires_only_unreferenced_generations(
) -> anyhow::Result<()> {
    let (_container, kv) = broker().await?;
    let io = NatsBlobKv { kv: &kv };
    let current = receipt(1, ReceiptPhase::Sealed);
    let orphan = receipt(2, ReceiptPhase::Sealed);
    for receipt in [&current, &orphan] {
        io.create(&receipt_key(&receipt.generation), encode_receipt(receipt)?)
            .await?;
        io.create(&chunk_key(&receipt.generation, 0), vec![1])
            .await?;
        io.create(&chunk_key(&receipt.generation, 1), vec![2])
            .await?;
    }
    let manifest = BlobManifest {
        generation: current.generation.clone(),
        length: 2,
        chunks: 2,
        digest: "00".repeat(32),
    };
    io.create(&kv_key("origin"), encode_manifest(&manifest)?)
        .await?;
    for index in 0..50 {
        kv.put(format!("unrelated{index}"), vec![0].into()).await?;
    }
    let record = io.next_receipt(1).await?.unwrap();
    assert_eq!(record.key, receipt_key(&current.generation));

    let swept = sweep_batch(&io, "server", 100_000).await?;

    assert!(swept.claimed);
    assert_eq!(swept.examined, 2);
    assert_eq!(swept.retired, 1);
    assert!(io.entry(&receipt_key(&current.generation)).await?.is_some());
    assert!(io
        .entry(&chunk_key(&current.generation, 0))
        .await?
        .is_some());
    assert!(io.entry(&receipt_key(&orphan.generation)).await?.is_none());
    assert!(io.entry(&chunk_key(&orphan.generation, 0)).await?.is_none());
    assert_eq!(sweep_batch(&io, "server", 100_001).await?.examined, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn real_open_receipt_survives_a_writer_resuming_after_its_first_reclaim() -> anyhow::Result<()>
{
    let (_container, kv) = broker().await?;
    let io = NatsBlobKv { kv: &kv };
    let mut receipt = receipt(3, ReceiptPhase::Open);
    let key = receipt_key(&receipt.generation);
    let receipt_revision = io.create(&key, encode_receipt(&receipt)?).await?;
    io.create(&chunk_key(&receipt.generation, 0), vec![1])
        .await?;

    assert_eq!(reclaim(&io, &key, 100_000).await?, Reclaim::Retained);
    io.create(&chunk_key(&receipt.generation, 1), vec![2])
        .await?;
    receipt.phase = ReceiptPhase::Sealed;
    io.update(&key, encode_receipt(&receipt)?, receipt_revision)
        .await?;
    let manifest = encode_manifest(&BlobManifest {
        generation: receipt.generation.clone(),
        length: 2,
        chunks: 2,
        digest: "00".repeat(32),
    })?;
    assert!(matches!(
        io.create(&kv_key("origin"), manifest).await,
        Err(durable_nats::store::StoreError::CasConflict)
    ));
    assert_eq!(reclaim(&io, &key, 100_001).await?, Reclaim::Retired);
    assert!(io.entry(&key).await?.is_none());
    assert!(io
        .entry(&chunk_key(&receipt.generation, 1))
        .await?
        .is_none());
    Ok(())
}
