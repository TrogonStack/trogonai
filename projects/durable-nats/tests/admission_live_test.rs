//! Live fair-admission measurements.
//!
//! Run with Docker:
//! `mise exec -- cargo test --locked --test admission_live_test -- --ignored --test-threads=1 --nocapture`
//!
//! Set `DURABLE_ADMISSION_RESULTS=1` to write `conformance/admission/results.json`.
//! Set `DURABLE_ADMISSION_NATS_URL` to use an isolated external broker instead
//! of a container.

mod admission_support;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use admission_support::*;
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::process::Command;

static TEST_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

fn test_lock() -> &'static tokio::sync::Mutex<()> {
    TEST_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct ScenarioSpec {
    name: &'static str,
    noisy: bool,
    same_partition: bool,
}

struct RepMeasurement {
    start_latency_ms: Vec<f64>,
    completion_latency_ms: Vec<f64>,
    completed_within_window: usize,
    completed_total: usize,
    window_ms: f64,
    flaky_attempts: usize,
    slow_completed: usize,
    slow_settle_failures: usize,
    noisy_heartbeat_latency_ms: Vec<f64>,
    consumer: Value,
    probe: Option<admission_support::ProbeResult>,
    worker_errors: Vec<String>,
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn admission_baseline() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let result = run_scenario(ScenarioSpec {
        name: "baseline",
        noisy: false,
        same_partition: true,
    })
    .await?;
    let summary = &result["summary"];
    assert_eq!(
        summary["completedTotal"].as_u64().unwrap_or_default(),
        (HEALTHY_BATCH * REPETITIONS) as u64,
        "baseline healthy batch must complete"
    );
    assert_eq!(
        summary["probeSettleOk"].as_bool(),
        Some(true),
        "baseline admitted probe must settle"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn admission_noisy_same_partition() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let result = run_scenario(ScenarioSpec {
        name: "noisy_same_partition",
        noisy: true,
        same_partition: true,
    })
    .await?;
    let summary = &result["summary"];
    assert_eq!(
        summary["completedTotal"].as_u64().unwrap_or_default(),
        (HEALTHY_BATCH * REPETITIONS) as u64,
        "admitted healthy work must eventually settle while a noisy origin shares the partition"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn admission_noisy_different_partition() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let result = run_scenario(ScenarioSpec {
        name: "noisy_different_partition",
        noisy: true,
        same_partition: false,
    })
    .await?;
    let summary = &result["summary"];
    assert_eq!(
        summary["completedTotal"].as_u64().unwrap_or_default(),
        (HEALTHY_BATCH * REPETITIONS) as u64,
        "healthy work must complete while a noisy origin uses another partition"
    );
    assert_eq!(
        summary["probeSettleOk"].as_bool(),
        Some(true),
        "admitted probe must settle with the noisy origin on another partition"
    );
    Ok(())
}

async fn run_scenario(spec: ScenarioSpec) -> anyhow::Result<Value> {
    let mut repetitions: Vec<RepMeasurement> = Vec::new();
    for repetition in 0..REPETITIONS {
        let mut broker = TestBroker::connect(PARTITIONS).await?;
        let healthy_origin = format!("admission-{}-healthy-{repetition}", spec.name);
        let healthy_partition = origin_partition(&healthy_origin, PARTITIONS);
        let noisy_origin = spec.noisy.then(|| {
            let wanted = if spec.same_partition {
                healthy_partition
            } else {
                1 - healthy_partition
            };
            origin_with_partition(
                &format!("admission-{}-noisy-{repetition}", spec.name),
                PARTITIONS,
                wanted,
            )
        });
        verify_partition(&broker.js, &healthy_origin, PARTITIONS).await?;
        if let Some(noisy) = &noisy_origin {
            verify_partition(&broker.js, noisy, PARTITIONS).await?;
        }
        broker
            .start_engine(PARTITIONS, MAX_DELIVER, RETRY_TTL_MS)
            .await?;

        let healthy_worker = spawn_worker(
            &broker.nc,
            &healthy_origin,
            Role::Healthy,
            HEALTHY_CONCURRENCY,
        )
        .await?;
        let probe_worker = spawn_worker(&broker.nc, &healthy_origin, Role::Probe, 1).await?;
        let slow_worker = match &noisy_origin {
            Some(origin) => {
                Some(spawn_worker(&broker.nc, origin, Role::Slow, SLOW_CONCURRENCY).await?)
            }
            None => None,
        };
        let flaky_worker = match &noisy_origin {
            Some(origin) => {
                Some(spawn_worker(&broker.nc, origin, Role::Flaky, FLAKY_CONCURRENCY).await?)
            }
            None => None,
        };

        let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
        if let Some(noisy) = &noisy_origin {
            for index in 0..SLOW_TASKS {
                let request = promise_create(
                    noisy,
                    &format!("slow-{repetition}-{index}"),
                    "slow-fn",
                    &format!("nats://{SLOW_SUBJECT}"),
                    json!({"index": index}),
                    timeout_at,
                );
                publish_request(&broker.js, noisy, &request).await?;
            }
            for index in 0..FLAKY_TASKS {
                let request = promise_create(
                    noisy,
                    &format!("flaky-{repetition}-{index}"),
                    "flaky-fn",
                    &format!("nats://{FLAKY_SUBJECT}"),
                    json!({"index": index}),
                    timeout_at,
                );
                publish_request(&broker.js, noisy, &request).await?;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        let sampler = spawn_sampler(&broker.js, PARTITIONS);
        let sampler_started = Instant::now();
        let probe_id = format!("probe-{repetition}");
        let probe_created = Instant::now();
        let probe_request = promise_create(
            &healthy_origin,
            &probe_id,
            "probe-fn",
            &format!("nats://{PROBE_SUBJECT}"),
            json!({}),
            timeout_at,
        );
        publish_request(&broker.js, &healthy_origin, &probe_request).await?;

        let batch_started = Instant::now();
        let mut create_times = HashMap::new();
        for index in 0..HEALTHY_BATCH {
            let id = format!("healthy-{repetition}-{index}");
            let request = promise_create(
                &healthy_origin,
                &id,
                "healthy-fn",
                &format!("nats://{HEALTHY_SUBJECT}"),
                json!({"index": index}),
                timeout_at,
            );
            let started = publish_timed(&broker.js, &healthy_origin, &request).await?;
            create_times.insert(id, started);
        }

        loop {
            let (completed, probe_done) = {
                let healthy = healthy_worker.metrics.lock().expect("metrics lock");
                let probe = probe_worker.metrics.lock().expect("metrics lock");
                (healthy.completed_at.len(), probe.probe.is_some())
            };
            let elapsed = batch_started.elapsed();
            if (completed >= HEALTHY_BATCH
                && probe_done
                && elapsed >= PROBE_DURATION + Duration::from_secs(1))
                || elapsed >= EVENTUAL_BOUND
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let measure_ended = Instant::now();
        let consumer_samples = sampler.stop().await;

        let (
            healthy_first,
            healthy_completed,
            healthy_errors,
            probe_first,
            probe_result,
            probe_errors,
        ) = {
            let healthy = healthy_worker.metrics.lock().expect("metrics lock");
            let probe = probe_worker.metrics.lock().expect("metrics lock");
            (
                healthy.first_execute.clone(),
                healthy.completed_at.clone(),
                healthy.errors.clone(),
                probe.first_execute.clone(),
                probe.probe.clone(),
                probe.errors.clone(),
            )
        };
        let mut measurement = RepMeasurement {
            start_latency_ms: Vec::new(),
            completion_latency_ms: Vec::new(),
            completed_within_window: 0,
            completed_total: 0,
            window_ms: measure_ended.duration_since(sampler_started).as_secs_f64() * 1000.0,
            flaky_attempts: 0,
            slow_completed: 0,
            slow_settle_failures: 0,
            noisy_heartbeat_latency_ms: Vec::new(),
            consumer: consumer_summary(&consumer_samples),
            probe: probe_result,
            worker_errors: [healthy_errors, probe_errors].concat(),
        };
        for (id, created) in &create_times {
            if let Some(first) = healthy_first.get(id) {
                measurement
                    .start_latency_ms
                    .push(first.duration_since(*created).as_secs_f64() * 1000.0);
            }
            if let Some(completed) = healthy_completed.get(id) {
                measurement
                    .completion_latency_ms
                    .push(completed.duration_since(*created).as_secs_f64() * 1000.0);
                measurement.completed_total += 1;
                if completed.duration_since(batch_started) <= MEASURE_WINDOW {
                    measurement.completed_within_window += 1;
                }
            }
        }
        if let Some(probe) = &mut measurement.probe {
            if let Some(first) = probe_first.get(&probe_id) {
                probe.start_latency_ms =
                    Some(first.duration_since(probe_created).as_secs_f64() * 1000.0);
            }
        }
        if let Some(worker) = &flaky_worker {
            let metrics = worker.metrics.lock().expect("metrics lock");
            measurement.flaky_attempts = metrics
                .attempts
                .iter()
                .filter(|at| **at >= batch_started && **at <= measure_ended)
                .count();
            measurement.worker_errors.extend(metrics.errors.clone());
        }
        if let Some(worker) = &slow_worker {
            let metrics = worker.metrics.lock().expect("metrics lock");
            measurement.slow_completed = metrics
                .slow_completed
                .iter()
                .filter(|at| **at >= batch_started && **at <= measure_ended)
                .count();
            measurement.slow_settle_failures = metrics.slow_settle_failures;
            measurement.noisy_heartbeat_latency_ms = metrics.heartbeat_latency_ms.clone();
            measurement.worker_errors.extend(metrics.errors.clone());
        }
        eprintln!(
            "MEASURED scenario={} repetition={} healthy_start_p50_ms={:.1} healthy_completion_p50_ms={:.1} completed={}/{} flaky_attempts={} slow_completed={} probe_settle={:?}",
            spec.name,
            repetition,
            summarize(&measurement.start_latency_ms).p50,
            summarize(&measurement.completion_latency_ms).p50,
            measurement.completed_total,
            HEALTHY_BATCH,
            measurement.flaky_attempts,
            measurement.slow_completed,
            measurement.probe.as_ref().map(|probe| probe.settle_ok),
        );

        repetitions.push(measurement);

        if let Some(worker) = slow_worker {
            worker.shutdown().await;
        }
        if let Some(worker) = flaky_worker {
            worker.shutdown().await;
        }
        probe_worker.shutdown().await;
        healthy_worker.shutdown().await;
        broker.stop().await?;
    }

    let all_starts: Vec<f64> = repetitions
        .iter()
        .flat_map(|rep| rep.start_latency_ms.clone())
        .collect();
    let all_completions: Vec<f64> = repetitions
        .iter()
        .flat_map(|rep| rep.completion_latency_ms.clone())
        .collect();
    let summary = json!({
        "healthyStartLatencyMs": summarize(&all_starts),
        "healthyCompletionLatencyMs": summarize(&all_completions),
        "completedTotal": repetitions.iter().map(|rep| rep.completed_total).sum::<usize>(),
        "completedWithinWindow": repetitions.iter().map(|rep| rep.completed_within_window).sum::<usize>(),
        "completionRateWithinWindow": round3(
            repetitions.iter().map(|rep| rep.completed_within_window).sum::<usize>() as f64
                / (HEALTHY_BATCH * REPETITIONS) as f64,
        ),
        "flakyAttempts": repetitions.iter().map(|rep| rep.flaky_attempts).sum::<usize>(),
        "slowCompleted": repetitions.iter().map(|rep| rep.slow_completed).sum::<usize>(),
        "slowSettleFailures": repetitions.iter().map(|rep| rep.slow_settle_failures).sum::<usize>(),
        "noisyHeartbeatLatencyMs": summarize(
            &repetitions
                .iter()
                .flat_map(|rep| rep.noisy_heartbeat_latency_ms.clone())
                .collect::<Vec<_>>(),
        ),
        "probeSettleOk": repetitions.iter().all(|rep| rep.probe.as_ref().is_some_and(|probe| probe.settle_ok)),
        "probeLeaseLost": repetitions.iter().any(|rep| rep.probe.as_ref().is_some_and(|probe| probe.lease_lost)),
        "probeHeartbeatTimeouts": repetitions.iter().map(|rep| rep.probe.as_ref().map_or(0, |probe| probe.heartbeat_timeouts)).sum::<usize>(),
    });
    let value = json!({
        "samePartition": spec.same_partition,
        "noisy": spec.noisy,
        "repetitions": repetitions.iter().map(|rep| rep.to_json()).collect::<Vec<_>>(),
        "summary": summary,
    });
    record_scenario(spec.name, value.clone())?;
    Ok(value)
}

impl RepMeasurement {
    fn to_json(&self) -> Value {
        json!({
            "windowMs": round3(self.window_ms),
            "healthyStartLatencyMs": summarize(&self.start_latency_ms),
            "healthyCompletionLatencyMs": summarize(&self.completion_latency_ms),
            "completedWithinWindow": self.completed_within_window,
            "completedTotal": self.completed_total,
            "flakyAttempts": self.flaky_attempts,
            "slowCompleted": self.slow_completed,
            "slowSettleFailures": self.slow_settle_failures,
            "noisyHeartbeatLatencyMs": summarize(&self.noisy_heartbeat_latency_ms),
            "consumer": self.consumer,
            "probe": self.probe,
            "workerErrors": self.worker_errors,
        })
    }
}

fn consumer_summary(samples: &[ConsumerSample]) -> Value {
    let mut by_partition = serde_json::Map::new();
    for partition in 0..PARTITIONS {
        let partition_samples: Vec<&ConsumerSample> = samples
            .iter()
            .filter(|sample| sample.partition == partition)
            .collect();
        let pending: Vec<f64> = partition_samples
            .iter()
            .map(|sample| sample.num_pending as f64)
            .collect();
        let ack_pending: Vec<f64> = partition_samples
            .iter()
            .map(|sample| sample.num_ack_pending as f64)
            .collect();
        let redelivered: Vec<f64> = partition_samples
            .iter()
            .map(|sample| sample.num_redelivered as f64)
            .collect();
        by_partition.insert(
            partition.to_string(),
            json!({
                "samples": partition_samples.len(),
                "pending": summarize(&pending),
                "ackPending": summarize(&ack_pending),
                "redelivered": summarize(&redelivered),
            }),
        );
    }
    json!(by_partition)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn admission_request_failures_starve_same_partition_as_current_behavior() -> anyhow::Result<()>
{
    let _guard = test_lock().lock().await;
    let mut broker = TestBroker::connect(PARTITIONS).await?;
    let healthy_origin = "admission-starvation-healthy";
    let healthy_partition = origin_partition(healthy_origin, PARTITIONS);
    let noisy_origin =
        origin_with_partition("admission-starvation-noisy", PARTITIONS, healthy_partition);
    verify_partition(&broker.js, healthy_origin, PARTITIONS).await?;
    verify_partition(&broker.js, &noisy_origin, PARTITIONS).await?;
    broker.start_engine(PARTITIONS, None, RETRY_TTL_MS).await?;

    let worker = spawn_worker(
        &broker.nc,
        healthy_origin,
        Role::Healthy,
        HEALTHY_CONCURRENCY,
    )
    .await?;
    broker
        .kv
        .put(
            &durable_nats::store::kv_key(&noisy_origin),
            b"not-json".to_vec().into(),
        )
        .await?;
    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
    for index in 0..64 {
        let request = promise_create(
            &noisy_origin,
            &format!("unreadable-{index}"),
            "unreadable-fn",
            &format!("nats://{SLOW_SUBJECT}"),
            json!({}),
            timeout_at,
        );
        publish_request(&broker.js, &noisy_origin, &request).await?;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let sampler = spawn_sampler(&broker.js, PARTITIONS);
    let started = Instant::now();
    let mut create_times = HashMap::new();
    for index in 0..5 {
        let id = format!("starved-healthy-{index}");
        let request = promise_create(
            healthy_origin,
            &id,
            "healthy-fn",
            &format!("nats://{HEALTHY_SUBJECT}"),
            json!({}),
            timeout_at,
        );
        create_times.insert(
            id,
            publish_timed(&broker.js, healthy_origin, &request).await?,
        );
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let samples = sampler.stop().await;
    let (completed, started_executes) = {
        let metrics = worker.metrics.lock().expect("metrics lock");
        let completed = create_times
            .keys()
            .filter(|id| metrics.completed_at.contains_key(*id))
            .count();
        let started_executes = create_times
            .keys()
            .filter(|id| metrics.first_execute.contains_key(*id))
            .count();
        (completed, started_executes)
    };
    eprintln!(
        "MEASURED request_failure_starvation completed={completed}/5 started={started_executes}/5 max_ack_pending={} elapsed_ms={}",
        samples
            .iter()
            .map(|sample| sample.num_ack_pending)
            .max()
            .unwrap_or_default(),
        started.elapsed().as_millis()
    );
    let value = json!({
        "healthyBatchSize": 5,
        "completedWithin5s": completed,
        "startedWithin5s": started_executes,
        "maxAckPending": samples.iter().map(|sample| sample.num_ack_pending).max().unwrap_or_default(),
        "consumer": consumer_summary(&samples),
    });
    record_scenario("request_failure_starvation", value)?;
    // This is current behavior, not a desired guarantee. A request that
    // cannot load its origin state is NAKed with a redelivery delay, and two
    // such messages fill both ack-pending slots on the partition.
    assert_eq!(
        completed, 0,
        "current behavior: one origin with unreadable state and unlimited request redelivery occupies both ack-pending slots, so a healthy origin on the same partition cannot start; this is recorded, not endorsed"
    );
    worker.shutdown().await;
    broker.stop().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn admission_admitted_work_is_blocked_by_request_failures() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let mut broker = TestBroker::connect(PARTITIONS).await?;
    let admitted_origin = "admission-admitted-work";
    let admitted_partition = origin_partition(admitted_origin, PARTITIONS);
    let noisy_origin =
        origin_with_partition("admission-admitted-noisy", PARTITIONS, admitted_partition);
    verify_partition(&broker.js, admitted_origin, PARTITIONS).await?;
    verify_partition(&broker.js, &noisy_origin, PARTITIONS).await?;
    broker.start_engine(PARTITIONS, None, RETRY_TTL_MS).await?;

    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
    let mut worker = broker.nc.subscribe(PROBE_SUBJECT).await?;
    let create = promise_create(
        admitted_origin,
        "admitted-probe",
        "probe-fn",
        &format!("nats://{PROBE_SUBJECT}"),
        json!({}),
        timeout_at,
    );
    publish_request(&broker.js, admitted_origin, &create).await?;
    let execute = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(message) = worker.next().await {
            let value: Value = serde_json::from_slice(&message.payload)?;
            if value["kind"] == "execute" && value["data"]["task"]["id"] == "admitted-probe" {
                return Ok::<Value, anyhow::Error>(value);
            }
        }
        anyhow::bail!("worker subscription closed")
    })
    .await??;
    let version = execute["data"]["task"]["version"]
        .as_i64()
        .unwrap_or_default() as i32;
    let acquired = rpc(
        &broker.nc,
        admitted_origin,
        "task.acquire",
        json!({
            "id": "admitted-probe",
            "version": version,
            "pid": "admission-admitted-probe",
            "ttl": PROBE_TTL_MS,
        }),
        Duration::from_secs(3),
    )
    .await?;
    assert_eq!(acquired.status, 200);
    let acquired_version = acquired.body["data"]["task"]["version"]
        .as_i64()
        .unwrap_or_default() as i32;

    broker
        .kv
        .put(
            &durable_nats::store::kv_key(&noisy_origin),
            b"not-json".to_vec().into(),
        )
        .await?;
    for index in 0..64 {
        let request = promise_create(
            &noisy_origin,
            &format!("admitted-noise-{index}"),
            "unreadable-fn",
            &format!("nats://{SLOW_SUBJECT}"),
            json!({}),
            timeout_at,
        );
        publish_request(&broker.js, &noisy_origin, &request).await?;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut heartbeat_timeouts = 0usize;
    let mut heartbeat_replies = 0usize;
    let mut get_timeouts = 0usize;
    let mut heartbeat_latency_ms = Vec::new();
    let probe_started = Instant::now();
    while probe_started.elapsed() < Duration::from_secs(5) {
        let started = Instant::now();
        match rpc(
            &broker.nc,
            admitted_origin,
            "task.heartbeat",
            json!({
                "pid": "admission-admitted-probe",
                "tasks": [{"id": "admitted-probe", "version": acquired_version}],
            }),
            Duration::from_secs(1),
        )
        .await
        {
            Ok(response) => {
                heartbeat_replies += 1;
                heartbeat_latency_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(response.status, 200);
            }
            Err(_) => heartbeat_timeouts += 1,
        }
        match rpc(
            &broker.nc,
            admitted_origin,
            "task.get",
            json!({"id": "admitted-probe"}),
            Duration::from_secs(1),
        )
        .await
        {
            Ok(_) => {}
            Err(_) => get_timeouts += 1,
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let settle_under_load = rpc(
        &broker.nc,
        admitted_origin,
        "task.fulfill",
        json!({
            "id": "admitted-probe",
            "version": acquired_version,
            "action": settle_action("admitted-probe", "resolved", json!({"probe": true})),
        }),
        Duration::from_secs(2),
    )
    .await;
    let settle_under_load_ok = settle_under_load
        .as_ref()
        .is_ok_and(|response| response.status == 200);

    broker
        .kv
        .put(
            &durable_nats::store::kv_key(&noisy_origin),
            serde_json::to_vec(&durable_nats::store::OriginState::new(&noisy_origin))?.into(),
        )
        .await?;
    let drain_started = Instant::now();
    let mut settle_after_drain = None;
    while drain_started.elapsed() < Duration::from_secs(20) {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Ok(response) = rpc(
            &broker.nc,
            admitted_origin,
            "task.get",
            json!({"id": "admitted-probe"}),
            Duration::from_secs(2),
        )
        .await
        {
            let task = &response.body["data"]["task"];
            if task["state"] == "acquired"
                && task["pid"].as_str() == Some("admission-admitted-probe")
            {
                let settle = rpc(
                    &broker.nc,
                    admitted_origin,
                    "task.fulfill",
                    json!({
                        "id": "admitted-probe",
                        "version": acquired_version,
                        "action": settle_action(
                            "admitted-probe",
                            "resolved",
                            json!({"probe": true}),
                        ),
                    }),
                    Duration::from_secs(3),
                )
                .await;
                settle_after_drain = Some(match settle {
                    Ok(response) => json!({"status": response.status}),
                    Err(error) => json!({"error": error.to_string()}),
                });
                break;
            }
            settle_after_drain = Some(json!({
                "observedTaskState": task["state"],
                "observedTaskVersion": task["version"],
                "timedOutSettleLaterCommitted": task["state"] == "fulfilled",
            }));
            break;
        }
    }

    eprintln!(
        "MEASURED admitted_under_request_failures heartbeat_replies={heartbeat_replies} heartbeat_timeouts={heartbeat_timeouts} get_timeouts={get_timeouts} settle_under_load_ok={settle_under_load_ok} settle_after_drain={settle_after_drain:?}"
    );
    let heartbeat_attempts = heartbeat_replies + heartbeat_timeouts;
    let value = json!({
        "leaseTtlMs": PROBE_TTL_MS,
        "heartbeatAttempts": heartbeat_attempts,
        "heartbeatReplies": heartbeat_replies,
        "heartbeatTimeouts": heartbeat_timeouts,
        "heartbeatLatencyMs": summarize(&heartbeat_latency_ms),
        "taskGetTimeouts": get_timeouts,
        "settleUnderLoadOk": settle_under_load_ok,
        "settleUnderLoad": match &settle_under_load {
            Ok(response) => json!({"status": response.status}),
            Err(error) => json!({"error": error.to_string()}),
        },
        "afterDrain": settle_after_drain,
    });
    record_scenario("admitted_work_under_request_failures", value)?;
    // This is current behavior, not a desired guarantee. Heartbeat and
    // settlement requests use the same partition consumer as the failing
    // origin, so admitted work freezes until the failure load drains.
    assert_eq!(
        heartbeat_replies, 0,
        "current behavior: a same-partition origin with unreadable state holds both ack-pending slots, so an already admitted task cannot renew its lease"
    );
    // This is current behavior, not a desired guarantee.
    assert!(
        !settle_under_load_ok,
        "current behavior: the same saturation also blocks settlement"
    );
    broker.stop().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn admission_overload_replies() -> anyhow::Result<()> {
    let _guard = test_lock().lock().await;
    let broker = TestBroker::connect(PARTITIONS).await?;
    let http_addr = free_local_addr()?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_durable-nats"))
        .args([
            "connect-serve",
            "--nats-url",
            &broker.nats_url,
            "--http-addr",
            &http_addr.to_string(),
            "--partitions",
            &PARTITIONS.to_string(),
            "--retry-ttl",
            &RETRY_TTL_MS.to_string(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    wait_for_http(&http, http_addr).await?;

    let same_origin = "admission-overload-same";
    let same_partition = origin_partition(same_origin, PARTITIONS);
    let noisy_origin =
        origin_with_partition("admission-overload-noisy", PARTITIONS, same_partition);
    let other_origin =
        origin_with_partition("admission-overload-other", PARTITIONS, 1 - same_partition);
    broker
        .kv
        .put(
            &durable_nats::store::kv_key(&noisy_origin),
            b"not-json".to_vec().into(),
        )
        .await?;
    let timeout_at = chrono::Utc::now().timestamp_millis() + 600_000;
    for index in 0..64 {
        let request = promise_create(
            &noisy_origin,
            &format!("overload-noise-{index}"),
            "unreadable-fn",
            &format!("nats://{SLOW_SUBJECT}"),
            json!({}),
            timeout_at,
        );
        publish_request(&broker.js, &noisy_origin, &request).await?;
    }
    let stop_flood = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flood = {
        let js = broker.js.clone();
        let noisy_origin = noisy_origin.clone();
        let stop = Arc::clone(&stop_flood);
        tokio::spawn(async move {
            let mut index = 1000usize;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                for _ in 0..8 {
                    let request = promise_create(
                        &noisy_origin,
                        &format!("overload-flood-{index}"),
                        "unreadable-fn",
                        &format!("nats://{SLOW_SUBJECT}"),
                        json!({}),
                        timeout_at,
                    );
                    let _ = publish_request(&js, &noisy_origin, &request).await;
                    index += 1;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
    };
    tokio::time::sleep(Duration::from_millis(750)).await;

    let nats_same = rpc(
        &broker.nc,
        same_origin,
        "promise.create",
        promise_create_data("nats-same", timeout_at),
        Duration::from_secs(3),
    )
    .await;
    let nats_other = rpc(
        &broker.nc,
        &other_origin,
        "promise.create",
        promise_create_data("nats-other", timeout_at),
        Duration::from_secs(3),
    )
    .await;
    let http_under_nats = http_create(&http, http_addr, same_origin, "http-under-nats").await;
    stop_flood.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = flood.await;

    let cas_origin = "admission-overload-cas";
    let mut requests = Vec::new();
    for index in 0..64 {
        let http = http.clone();
        let id = format!("cas-{index}");
        requests.push(tokio::spawn(async move {
            http_create(&http, http_addr, cas_origin, &id).await
        }));
    }
    let mut cas_statuses = std::collections::BTreeMap::<u16, usize>::new();
    let mut cas_error = None;
    for reply in futures::future::join_all(requests)
        .await
        .into_iter()
        .flatten()
    {
        *cas_statuses.entry(reply.status).or_default() += 1;
        if reply.status >= 400 && cas_error.is_none() {
            cas_error = Some(reply);
        }
    }

    let value = json!({
        "natsSamePartition": rpc_outcome(&nats_same),
        "natsOtherPartition": rpc_outcome(&nats_other),
        "connectUnderNatsOverload": http_under_nats,
        "connectConcurrentStatuses": cas_statuses,
        "connectConcurrentError": cas_error,
    });
    eprintln!("MEASURED overload_replies {value}");
    record_scenario("overload_replies", value)?;

    assert!(
        nats_same.is_err(),
        "current behavior: a NATS caller behind same-partition request failures receives no overload reply"
    );
    assert!(
        nats_other.is_ok(),
        "a caller on the other partition should still receive a reply"
    );

    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    drop(broker);
    Ok(())
}

fn promise_create_data(id: &str, timeout_at: i64) -> Value {
    json!({
        "id": id,
        "timeoutAt": timeout_at,
        "param": {"data": encoded(&json!({}))},
        "tags": {},
    })
}

fn rpc_outcome(result: &anyhow::Result<RpcResponse>) -> Value {
    match result {
        Ok(response) => json!({
            "status": response.status,
            "latencyMs": round3(response.latency.as_secs_f64() * 1000.0),
            "body": response.body,
        }),
        Err(error) => json!({"error": error.to_string()}),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
struct HttpReply {
    status: u16,
    latency_ms: f64,
    retry_after: Option<String>,
    body: String,
}

async fn http_create(
    http: &reqwest::Client,
    addr: std::net::SocketAddr,
    origin: &str,
    id: &str,
) -> HttpReply {
    let started = Instant::now();
    let response = http
        .post(format!(
            "http://{addr}/durable_nats.v1.PromiseService/Create"
        ))
        .header("content-type", "application/json")
        .body(
            json!({
                "origin": origin,
                "id": id,
                "timeoutAt": chrono::Utc::now().timestamp_millis() + 600_000,
            })
            .to_string(),
        )
        .send()
        .await;
    match response {
        Ok(response) => {
            let status = response.status().as_u16();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let body = response.text().await.unwrap_or_default();
            HttpReply {
                status,
                latency_ms: round3(started.elapsed().as_secs_f64() * 1000.0),
                retry_after,
                body: body.chars().take(500).collect(),
            }
        }
        Err(error) => HttpReply {
            status: 0,
            latency_ms: round3(started.elapsed().as_secs_f64() * 1000.0),
            retry_after: None,
            body: error.to_string(),
        },
    }
}

fn free_local_addr() -> anyhow::Result<std::net::SocketAddr> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?)
}

async fn wait_for_http(http: &reqwest::Client, addr: std::net::SocketAddr) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let response = http
                .post(format!("http://{addr}/durable_nats.v1.EngineService/Info"))
                .header("content-type", "application/json")
                .body("{}")
                .send()
                .await;
            if response.is_ok_and(|response| response.status().is_success()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("connect-serve did not become ready"))
}
