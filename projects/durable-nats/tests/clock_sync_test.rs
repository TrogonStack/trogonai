//! Uses Docker by default. Set `DURABLE_CLOCK_SYNC_NATS_URL` to an owned
//! loopback NATS server to avoid Docker. Marked `#[ignore]` so it is skipped
//! by default. Run with:
//!
//!   cargo test --test clock_sync_test -- --ignored
//!
//! The cases share the process-wide probe key and are serialized by a test-only
//! async mutex so the default parallel test runner remains reliable.

use durable_nats::clock::ServerClock;
use futures::StreamExt;
use std::sync::OnceLock;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    ContainerAsync, GenericImage, ImageExt,
};
use tokio::sync::watch;
use trogon_nats::test_support::{published_port, start_tied};

const SKEW_MILLIS: i64 = 60_000;

fn test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn broker() -> anyhow::Result<(Option<ContainerAsync<GenericImage>>, String)> {
    if let Ok(address) = std::env::var("DURABLE_CLOCK_SYNC_NATS_URL") {
        let parsed = url::Url::parse(&address)?;
        anyhow::ensure!(
            parsed.scheme() == "nats"
                && matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]"))
                && parsed.port().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && matches!(parsed.path(), "" | "/")
                && parsed.query().is_none()
                && parsed.fragment().is_none(),
            "clock sync regression requires an owned literal-loopback broker"
        );
        return Ok((None, address));
    }

    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    Ok((Some(container), format!("nats://127.0.0.1:{port}")))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn startup_probe_syncs_a_server_that_has_received_no_deliveries() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let (_container, address) = broker().await?;
    let nc = {
        let __nats_address = address;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc);
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let clock =
        ServerClock::with_local_source(|| chrono::Utc::now().timestamp_millis() - SKEW_MILLIS);
    let (_tx, rx) = watch::channel(true);
    durable_nats::clock_sync::start(kv.clone(), clock.clone(), rx).await;

    let health = clock.deadline_diagnostics();
    assert_eq!(health.state, durable_nats::clock::Readiness::Healthy);
    assert_eq!(
        health.authority.unwrap().stream_created_nanos,
        kv.stream.get_info().await?.created.unix_timestamp_nanos()
    );
    assert!(health.age_ms.is_some() && health.uncertainty_ms.is_some());
    assert!(health.offset_ms.is_some());
    assert!(clock.deadline_now().is_some());

    let drift = chrono::Utc::now().timestamp_millis() - clock.now();
    assert!(
        drift.abs() < SKEW_MILLIS / 2,
        "clock still {drift}ms away from the server after startup"
    );

    let mut keys = kv.keys().await?;
    while let Some(key) = keys.next().await {
        assert!(!key?.starts_with(durable_nats::constants::CLOCK_KEY_PREFIX));
    }
    let clock_subjects = format!(
        "{}{}>",
        kv.prefix,
        durable_nats::constants::CLOCK_KEY_PREFIX
    );
    let mut left = kv.stream.info_with_subjects(clock_subjects).await?;
    assert!(
        left.next().await.is_none(),
        "clock probe left messages in the bucket"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_recreated_stream_requires_a_new_deadline_sample() -> anyhow::Result<()> {
    use durable_nats::clock::{ClockFailure, Readiness, PROBE_TIMEOUT};
    use durable_nats::clock_sync::{probe, start};

    let _guard = test_lock().lock().await;
    let (_container, address) = broker().await?;
    let js = async_nats::jetstream::new({
        let __nats_address = address;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?);
    // Only replace a bucket owned by this test, including on a loopback broker.
    let config = async_nats::jetstream::kv::Config {
        bucket: format!("clock_test_{:016x}", rand::random::<u64>()),
        ..Default::default()
    };
    let kv = js.create_key_value(config.clone()).await?;
    let clock = ServerClock::new();
    clock.observe_probe(probe(&kv, &clock).await?);
    let initial = clock.deadline_diagnostics();
    assert_eq!(initial.state, Readiness::Healthy);
    let original = initial.authority.unwrap();

    js.delete_key_value(&config.bucket).await?;
    let (stop, rx) = watch::channel(true);
    start(kv.clone(), clock.clone(), rx).await;
    stop.send(false)?;
    tokio::time::timeout(PROBE_TIMEOUT, stop.closed()).await?;
    let outage = clock.deadline_diagnostics();
    assert_eq!(outage.state, Readiness::Degraded);
    assert_eq!(outage.failure_cause, Some(ClockFailure::ProbeFailed));
    assert!(outage.deadline_now_ms.is_some());
    assert_eq!(outage.authority.as_ref(), Some(&original));

    // Reuse the old handle. Check the gap between observing the replacement
    // and installing its sample, even though the bucket name stayed the same.
    let replacement = js.create_key_value(config.clone()).await?;
    let created = replacement
        .stream
        .get_info()
        .await?
        .created
        .unix_timestamp_nanos();
    let sample = probe(&kv, &clock).await?;
    let changed = clock.deadline_diagnostics();
    assert_ne!(original.stream_created_nanos, created);
    assert_eq!(
        changed.authority.as_ref().unwrap().stream_created_nanos,
        created
    );
    assert_eq!(changed.state, Readiness::Unready);
    assert_eq!(changed.failure_cause, Some(ClockFailure::LeadershipChanged));
    assert_eq!(clock.deadline_now(), None);

    clock.observe_probe(sample);
    let recovered = clock.deadline_diagnostics();
    assert_eq!(recovered.state, Readiness::Healthy);
    assert_eq!(recovered.failure_cause, None);
    assert_eq!(recovered.authority, changed.authority);
    assert!(recovered.deadline_now_ms.is_some());
    js.delete_key_value(&config.bucket).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_clock_shared_by_both_transports_is_probed_by_one_loop() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let (_container, address) = broker().await?;
    let nc = {
        let __nats_address = address;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc);
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let clock = ServerClock::with_local_source(|| chrono::Utc::now().timestamp_millis());
    let (_tx, rx) = watch::channel(true);
    durable_nats::clock_sync::start(kv.clone(), clock.clone(), rx.clone()).await;
    assert!(clock.begin_sync().is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn startup_sweeps_purge_markers_left_by_earlier_probes() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let (_container, address) = broker().await?;
    let nc = {
        let __nats_address = address;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc);
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let stale = format!(
        "{}0123456789abcdef",
        durable_nats::constants::CLOCK_KEY_PREFIX
    );
    kv.put(&stale, bytes::Bytes::from_static(b"1")).await?;
    kv.purge(&stale).await?;
    kv.put("keep", bytes::Bytes::from_static(b"1")).await?;

    let clock = ServerClock::with_local_source(|| chrono::Utc::now().timestamp_millis());
    let (_tx, rx) = watch::channel(true);
    durable_nats::clock_sync::start(kv.clone(), clock, rx).await;

    let clock_subjects = format!(
        "{}{}>",
        kv.prefix,
        durable_nats::constants::CLOCK_KEY_PREFIX
    );
    let mut left = kv.stream.info_with_subjects(clock_subjects).await?;
    assert!(
        left.next().await.is_none(),
        "stale clock markers survived startup"
    );
    assert!(kv.get("keep").await?.is_some());
    Ok(())
}
