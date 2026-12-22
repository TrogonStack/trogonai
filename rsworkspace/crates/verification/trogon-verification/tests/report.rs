use std::time::Duration;

use anyhow::{Context, Result};
use async_nats::{
    HeaderMap,
    jetstream::{
        consumer::{AckPolicy, pull},
        stream::Config,
    },
};
use futures_util::StreamExt;
use prost::Message;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_verification::{
    report::{Delivery, Provider, RecordedSlot, ReportStore, Role, State, digest, operation_id, run_fixture},
    wire::{
        BindReportLease, CompleteReport, FailReport, FlagUnknownRun, ReportCommand, RequestReportCommand,
        RequestReportRun, SkipReport, report_command::Action,
    },
};

const TARGET: &str = "trogonai.report.v1.delivery.example";
const FIXED: &[u8] = b"monthly";
const NOW: u64 = 1_800_000_000;
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);

fn slot(sequence: u64, expired: bool) -> RecordedSlot {
    RecordedSlot {
        schedule_id: "close".into(),
        sequence,
        due_at: "2027-01-15T08:00:00Z".into(),
        expired,
        destination: TARGET.into(),
        source_event: format!("scheduler/{sequence}"),
        fixed_input_digest: digest(FIXED),
    }
}

async fn deliver(
    server: &JetStreamTestServer,
    store: &ReportStore,
    slot: &RecordedSlot,
    bytes: &[u8],
) -> Result<Delivery> {
    let js = server.jetstream().await;
    let input = js
        .get_or_create_stream(Config {
            name: "REPORT_INPUT".into(),
            subjects: vec![TARGET.into()],
            ..Config::default()
        })
        .await?;
    let consumer = input
        .get_or_create_consumer(
            "reports",
            pull::Config {
                durable_name: Some("reports".into()),
                filter_subject: TARGET.into(),
                ack_policy: AckPolicy::Explicit,
                ..pull::Config::default()
            },
        )
        .await?;
    let mut headers = HeaderMap::new();
    headers.insert("Trogon-Schedule-Id", slot.schedule_id.as_str());
    headers.insert("Trogon-Schedule-Occurrence-Sequence", slot.sequence.to_string());
    headers.insert("Trogon-Schedule-Occurrence-At", slot.due_at.as_str());
    if slot.expired {
        headers.insert("Trogon-Schedule-Occurrence-Expired", "true");
    }
    let mut messages = consumer
        .batch()
        .max_messages(1)
        .expires(DELIVERY_TIMEOUT)
        .messages()
        .await?;
    assert_eq!(consumer.get_info().await?.num_ack_pending, 0);
    js.publish_with_headers(TARGET, headers, bytes.to_vec().into())
        .await?
        .await?;
    let message = tokio::time::timeout(DELIVERY_TIMEOUT, messages.next())
        .await?
        .context("expected a scheduled delivery")?
        .map_err(anyhow::Error::from_boxed)?;
    store.consume(&message, slot, NOW).await
}

fn command(id: &str, expected_version: u64, action: Action) -> ReportCommand {
    ReportCommand {
        schedule_id: "close".into(),
        occurrence_sequence: 7,
        command_id: id.into(),
        expected_version,
        action: Some(action),
    }
}

#[tokio::test]
async fn durable_delivery_is_idempotent_and_expiry_survives_redrive() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = ReportStore::open(server.client().await, "example", 1).await?;
    let original = slot(7, true);
    let Delivery::Recorded(initial) = deliver(&server, &store, &original, FIXED).await? else {
        anyhow::bail!("first delivery quarantined");
    };
    assert!(!initial.recovered);
    let skipped = command(
        "skip",
        1,
        Action::SkipReport(SkipReport {
            reason: "expired".into(),
        }),
    );
    assert!(store.submit(Role::Adapter, NOW, &skipped).await.is_err());
    assert!(store.submit(Role::Planner, NOW, &skipped).await?.refusal.is_none());
    let resumed = ReportStore::resume(server.client().await, "example", 1, &store.incarnation()).await?;
    let Delivery::Recorded(retry) = deliver(&server, &resumed, &original, FIXED).await? else {
        anyhow::bail!("repeat delivery quarantined");
    };
    assert!(retry.recovered);
    assert_eq!(retry.sequence, initial.sequence);
    assert_eq!(retry.version, 1);
    assert_eq!(
        deliver(&server, &resumed, &original, b"changed").await?,
        Delivery::Quarantined
    );
    let changed = slot(7, false);
    assert_eq!(
        deliver(&server, &resumed, &changed, FIXED).await?,
        Delivery::Quarantined
    );
    let js = server.jetstream().await;
    assert_eq!(js.get_stream("REPORT_RUNS").await?.cached_info().state.messages, 4);
    assert!(js.get_stream("VERIFICATION_JOURNAL").await.is_err());
    assert_eq!(resumed.view("close", 7).await?.state, State::Skipped);
    Ok(())
}

#[tokio::test]
async fn dispatch_is_exclusive_and_uncertainty_requires_matching_late_proof() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = ReportStore::open(server.client().await, "example", 1).await?;
    let other = ReportStore::resume(server.client().await, "example", 1, &store.incarnation()).await?;
    deliver(&server, &store, &slot(7, false), FIXED).await?;
    let spec = Provider::WasmCloud.fixture_spec(digest(FIXED), NOW + 10);
    let operation = operation_id("example", "close", 7, &spec);
    let start = command(
        "start",
        1,
        Action::RequestReportRun(RequestReportRun {
            operation_id: operation.clone(),
            spec: Some(spec.clone()),
        }),
    );
    let (first, second) = tokio::join!(
        store.submit(Role::Planner, NOW, &start),
        other.submit(Role::Planner, NOW, &start)
    );
    let (first, second) = (first?, second?);
    assert_ne!(first.recovered, second.recovered);
    assert_eq!(first.sequence, second.sequence);
    assert!(first.refusal.is_none());
    let unknown = command(
        "uncertain",
        2,
        Action::FlagUnknownRun(FlagUnknownRun {
            phase: "create".into(),
            key: operation.clone(),
            diagnostic_ref: "lost".into(),
        }),
    );
    assert!(store.submit(Role::Reconciler, NOW, &unknown).await?.refusal.is_none());
    let failure = command(
        "timeout",
        3,
        Action::FailReport(FailReport {
            phase: "create".into(),
            key: operation.clone(),
            reason: "timeout".into(),
            failure_ref: "lost".into(),
            conclusive: false,
            effect_possible: true,
        }),
    );
    assert!(store.submit(Role::Reconciler, NOW, &failure).await?.refusal.is_some());
    assert_eq!(other.view("close", 7).await?.state, State::CreationUnknown);
    let lease = command(
        "bind",
        3,
        Action::BindReportLease(BindReportLease {
            operation_id: operation.clone(),
            lease_id: "lease".into(),
            correlation_id: "id".into(),
            broker_receipt_ref: "fixture-allocation".into(),
            spec_digest: digest(&spec.encode_to_vec()),
            provider: "wasmcloud".into(),
            worker_attempt: "worker".into(),
            allocated: true,
            isolation_verified: true,
            ..Default::default()
        }),
    );
    assert!(store.submit(Role::Adapter, NOW + 50, &lease).await?.refusal.is_none());
    let forbidden = command(
        "second",
        4,
        Action::RequestReportCommand(RequestReportCommand {
            lease_id: "lease".into(),
            ..Default::default()
        }),
    );
    assert!(
        store
            .submit(Role::Adapter, NOW + 50, &forbidden)
            .await?
            .refusal
            .is_some()
    );
    let uncertain = command(
        "lost",
        4,
        Action::FlagUnknownRun(FlagUnknownRun {
            phase: "execute".into(),
            key: operation.clone(),
            diagnostic_ref: "result missing".into(),
        }),
    );
    assert!(
        store
            .submit(Role::Reconciler, NOW + 50, &uncertain)
            .await?
            .refusal
            .is_none()
    );
    let mut done = CompleteReport {
        lease_id: "lease".into(),
        execution_key: operation,
        worker_attempt: "worker".into(),
        receipt_ref: "fixture-success".into(),
        result_ref: digest(b"complete"),
        output: b"complete".to_vec(),
        exit_verified: true,
        truncated: true,
        ..Default::default()
    };
    let truncated = command("truncated", 5, Action::CompleteReport(done.clone()));
    assert!(
        store
            .submit(Role::Reconciler, NOW + 60, &truncated)
            .await?
            .refusal
            .is_some()
    );
    done.truncated = false;
    let completed = command("completed", 5, Action::CompleteReport(done));
    assert!(
        store
            .submit(Role::Reconciler, NOW + 60, &completed)
            .await?
            .refusal
            .is_none()
    );
    let view = other.view("close", 7).await?;
    assert_eq!(view.state, State::Completed);
    assert!(view.cleanup_pending());
    assert!(store.submit(Role::Planner, NOW + 60, &start).await?.recovered);
    Ok(())
}

#[tokio::test]
async fn sandbox_fixture_separates_creation_execution_and_cleanup() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    for (seq, provider) in [(1, Provider::WasmCloud), (2, Provider::Kubernetes)] {
        let result = run_fixture(server.client().await, "example", provider, "close", seq).await?;
        assert_eq!(result.state, State::Completed);
        assert_eq!(
            result.execution_key == result.operation_id,
            provider == Provider::WasmCloud
        );
        assert_eq!(result.version, if provider == Provider::WasmCloud { 5 } else { 6 });
        assert!(!result.cleanup_receipt.is_empty());
        assert!(!result.cleanup_pending());
        assert_eq!(
            run_fixture(server.client().await, "example", provider, "close", seq).await?,
            result
        );
    }
    Ok(())
}

#[tokio::test]
async fn missed_deadline_needs_a_conclusive_failure_and_cannot_reopen() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let store = ReportStore::open(server.client().await, "example", 1).await?;
    let delivery = slot(7, false);
    deliver(&server, &store, &delivery, FIXED).await?;
    let spec = Provider::Kubernetes.fixture_spec(digest(FIXED), NOW + 5);
    let request = RequestReportRun {
        operation_id: operation_id("example", "close", 7, &spec),
        spec: Some(spec),
    };
    let late = command("late", 1, Action::RequestReportRun(request.clone()));
    let rejection = store.submit(Role::Planner, NOW + 5, &late).await?;
    assert!(rejection.refusal.is_some());
    assert_eq!(rejection.version, 1);
    let failure = command(
        "declined",
        1,
        Action::FailReport(FailReport {
            phase: "admission".into(),
            key: delivery.source_event,
            reason: "admission_deadline_elapsed".into(),
            failure_ref: "fixture/denied".into(),
            effect_possible: false,
            conclusive: true,
        }),
    );
    assert!(
        store
            .submit(Role::Reconciler, NOW + 5, &failure)
            .await?
            .refusal
            .is_none()
    );
    let reopen = command("reopen", 2, Action::RequestReportRun(request));
    assert!(store.submit(Role::Planner, NOW + 6, &reopen).await?.refusal.is_some());
    let retry = store.submit(Role::Planner, NOW + 7, &late).await?;
    assert!(retry.recovered);
    assert_eq!(retry.refusal, rejection.refusal);
    assert_eq!(retry.sequence, rejection.sequence);
    let final_view = store.view("close", 7).await?;
    assert_eq!(final_view.state, State::Failed);
    assert!(final_view.lease_id.is_empty());
    assert!(!final_view.cleanup_pending());
    Ok(())
}
