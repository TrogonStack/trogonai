//! Uses Docker by default. Set `DURABLE_SWEEP_NATS_URL` to an owned
//! literal-loopback JetStream broker to avoid Docker. Marked `#[ignore]` so it
//! is skipped by default. Run with:
//!
//!   cargo test --test outbox_sweep_lease_test -- --ignored

use durable_nats::clock::ServerClock;
use durable_nats::constants::{OUTBOX_SWEEP_KEY, OUTBOX_SWEEP_LEASE};
use durable_nats::recovery::claim_sweep;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

fn clock_ahead_by(millis: i64) -> ServerClock {
    ServerClock::with_local_source(move || chrono::Utc::now().timestamp_millis() + millis)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn servers_sharing_a_bucket_take_turns_sweeping_it() -> anyhow::Result<()> {
    let (_container, url) = if let Ok(url) = std::env::var("DURABLE_SWEEP_NATS_URL") {
        anyhow::ensure!(
            url.starts_with("nats://127.0.0.1:") || url.starts_with("nats://[::1]:"),
            "sweep lease regression requires a literal-loopback broker"
        );
        (None, url)
    } else {
        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_cmd(["-js"])
        })
        .await?;
        let port = published_port(&container, 4222).await;
        (Some(container), format!("nats://127.0.0.1:{port}"))
    };
    let first = durable_nats::stream::ensure_kv(&async_nats::jetstream::new({
        let __nats_address = &url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?))
    .await?;
    let second = durable_nats::stream::ensure_kv(&async_nats::jetstream::new({
        let __nats_address = &url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?))
    .await?;
    let now = clock_ahead_by(0);

    assert!(
        claim_sweep(&first, &now).await,
        "an unclaimed sweep is free"
    );
    assert!(
        !claim_sweep(&second, &now).await,
        "a second server swept within the first one's lease"
    );
    assert!(
        !claim_sweep(&first, &now).await,
        "a server swept twice within one lease"
    );

    let lease = i64::try_from(OUTBOX_SWEEP_LEASE.as_millis())?;
    let later = clock_ahead_by(lease + 1_000);
    assert!(
        claim_sweep(&second, &later).await,
        "an expired claim must let another server sweep"
    );

    first.delete(OUTBOX_SWEEP_KEY).await?;
    assert!(
        claim_sweep(&first, &later).await,
        "a deleted claim must not block the sweep"
    );
    Ok(())
}
