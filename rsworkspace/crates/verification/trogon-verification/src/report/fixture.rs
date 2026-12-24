use anyhow::{Result, ensure};
use async_nats::HeaderMap;
use prost::Message;

use crate::wire::{
    BindReportLease, CompleteReport, ConfirmReportCleanup, ReportCommand, RequestReportCommand, RequestReportRun,
    report_command::Action,
};

use super::{
    Delivery, Provider, RecordedSlot, ReportStore, ReportView, Role,
    constants::{DUE, SCHEDULE, SEQUENCE},
    digest, execution_key, operation_id,
};

/// Exercise a deterministic sandbox fixture. This path never requests a real lease or launches a workload.
pub async fn run_fixture(
    client: async_nats::Client,
    application: &str,
    provider: Provider,
    schedule_id: &str,
    occurrence_sequence: u64,
) -> Result<ReportView> {
    let store = ReportStore::open(client, application, 1).await?;
    let now = 1_800_000_000;
    let fixed = b"fixture report";
    let slot = RecordedSlot {
        schedule_id: schedule_id.into(),
        sequence: occurrence_sequence,
        due_at: "2027-01-15T08:00:00Z".into(),
        expired: false,
        source_event: format!("fixture/{schedule_id}/{occurrence_sequence}"),
        fixed_input_digest: digest(fixed),
        destination: format!("trogonai.report.v1.delivery.{application}"),
    };
    let mut headers = HeaderMap::new();
    headers.insert(SCHEDULE, schedule_id);
    headers.insert(SEQUENCE, occurrence_sequence.to_string());
    headers.insert(DUE, slot.due_at.as_str());
    let delivery = store.ingest(&slot.destination, &headers, fixed, &slot, now).await?;
    ensure!(
        matches!(delivery, Delivery::Recorded(_)),
        "fixture delivery was quarantined"
    );

    let spec = provider.fixture_spec(slot.fixed_input_digest, now + 120);
    let operation = operation_id(application, schedule_id, occurrence_sequence, &spec);
    let lease = format!("lease_{operation}");
    let worker = format!("worker_{operation}");
    let execution = match provider {
        Provider::Kubernetes => execution_key(&operation, &lease, &spec.command_digest),
        Provider::WasmCloud => operation.clone(),
    };
    let mut actions = vec![
        (
            Role::Planner,
            Action::RequestReportRun(RequestReportRun {
                operation_id: operation.clone(),
                spec: Some(spec.clone()),
            }),
        ),
        (
            Role::Adapter,
            Action::BindReportLease(BindReportLease {
                operation_id: operation.clone(),
                lease_id: lease.clone(),
                correlation_id: operation.clone(),
                broker_receipt_ref: format!("fixture/allocation/{operation}"),
                spec_digest: digest(&spec.encode_to_vec()),
                provider: spec.provider,
                worker_attempt: worker.clone(),
                allocated: true,
                compensated: false,
                isolation_verified: true,
                idle: provider == Provider::Kubernetes,
            }),
        ),
    ];
    if provider == Provider::Kubernetes {
        actions.push((
            Role::Adapter,
            Action::RequestReportCommand(RequestReportCommand {
                lease_id: lease.clone(),
                execution_key: execution.clone(),
                command_digest: spec.command_digest,
            }),
        ));
    }
    let output = format!("fixture {application}/{schedule_id}/{occurrence_sequence}").into_bytes();
    actions.push((
        Role::Reconciler,
        Action::CompleteReport(CompleteReport {
            lease_id: lease.clone(),
            execution_key: execution.clone(),
            worker_attempt: worker.clone(),
            receipt_ref: format!("fixture/completion/{execution}"),
            result_ref: digest(&output),
            output,
            exit_verified: true,
            truncated: false,
            handle: format!("fixture/handle/{execution}"),
        }),
    ));
    actions.push((
        Role::Reconciler,
        Action::ConfirmReportCleanup(ConfirmReportCleanup {
            lease_id: lease,
            worker_attempt: worker,
            receipt_ref: format!("fixture/cleanup/{operation}"),
        }),
    ));
    for (step, (role, action)) in actions.into_iter().enumerate() {
        let command = ReportCommand {
            schedule_id: schedule_id.into(),
            occurrence_sequence,
            command_id: format!("fixture_{operation}_{step}"),
            expected_version: step as u64 + 1,
            action: Some(action),
        };
        let receipt = store.submit(role, now, &command).await?;
        ensure!(
            receipt.refusal.is_none(),
            "fixture step {step} refused: {:?}",
            receipt.refusal
        );
    }
    store.view(schedule_id, occurrence_sequence).await
}
