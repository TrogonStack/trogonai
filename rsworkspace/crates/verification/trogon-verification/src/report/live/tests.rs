use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use async_nats::jetstream::stream::Config;
use futures_util::StreamExt;
use tokio::time::timeout;
use trogon_nats::test_support::{JetStreamTestServer, confirm_subscribed};
use trogon_sandbox_client::SandboxClient;
use trogon_sandbox_contract::{
    DeleteLeaseRequest, DeleteLeaseResponse, GetOperationRequest, GetOperationResponse, LeaseCreation, LeaseGranted,
    LeaseId, LifecycleEvent, OperationId, OperationRecord, OperationResult, OperationState, OutputStream, ProviderKind,
    SandboxId,
};

use super::{Instant, LiveRequest, Run, ScheduleOccurrenceRecorded};
use prost::Message;

use crate::{
    report::{
        Provider, ReportStore, ReportView, State,
        constants::{EVIDENCE, LIFECYCLE},
        digest, operation_id,
    },
    wire::{CompleteReport, ReportCommand, ReportSpec, RequestReportRun, report_command::Action},
};

fn live_request(schedule_id: &str) -> LiveRequest {
    LiveRequest {
        schedule_id: schedule_id.into(),
        due_at: "2026-01-01T00:00:00Z".into(),
        provider: Provider::Kubernetes,
        image_digest: digest(b"image"),
        registry_port: 2048,
        source_sequence: 3,
    }
}

#[test]
fn source_subject_ends_in_the_hex_uuid_of_an_object_id() {
    let subject = live_request("schedule_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c01")
        .source_subject()
        .ok();
    assert_eq!(
        subject.as_deref(),
        Some("scheduler.schedules.events.0198fa2f6d0a7b1a8cf9f762e73a1c01")
    );
    for id in [
        "report",
        "schedule_",
        "schedule_>",
        "0198fa2f6d0a7b1a8cf9f762e73a1c01",
        "sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c01",
        "schedule_0198fa2f6d0a7b1a8cf9f762e73a1c01",
        "schedule_0198FA2F-6D0A-7B1A-8CF9-F762E73A1C01",
    ] {
        assert!(live_request(id).source_subject().is_err(), "{id}");
    }
}

#[test]
fn schedule_source_must_match_the_occurrence_not_just_the_subject() {
    let request = live_request("report");
    let mut event = ScheduleOccurrenceRecorded {
        schedule_id: "report".into(),
        sequence: 1,
        occurrence_at: Some(Instant {
            seconds: 1767225600,
            nanos: 0,
        }),
        recorded_at: Some(Instant {
            seconds: 1767225601,
            nanos: 0,
        }),
        expired: false,
    };
    assert!(request.verify_source(&event.encode_to_vec()).is_ok());
    event.sequence = 2;
    assert!(request.verify_source(&event.encode_to_vec()).is_err());
    event.sequence = 1;
    event.expired = true;
    assert!(request.verify_source(&event.encode_to_vec()).is_err());
    event.expired = false;
    event.occurrence_at = event.recorded_at.clone();
    assert!(request.verify_source(&event.encode_to_vec()).is_err());
}

fn request(spec: ReportSpec) -> ReportCommand {
    ReportCommand {
        schedule_id: "close".into(),
        occurrence_sequence: 1,
        expected_version: 1,
        command_id: "claim".into(),
        action: Some(Action::RequestReportRun(RequestReportRun {
            operation_id: operation_id("example", "close", 1, &spec),
            spec: Some(spec),
        })),
    }
}

#[test]
fn a_live_occurrence_pins_provider_image_command_and_output() -> Result<()> {
    let image = digest(b"local-image");
    for provider in [Provider::WasmCloud, Provider::Kubernetes] {
        let spec = provider.live_spec(&image, 120)?;
        let mut view = ReportView {
            version: 1,
            state: State::Recorded,
            input_digest: spec.input_digest.clone(),
            policy_ref: provider.live_policy().into(),
            ..ReportView::default()
        };
        assert!(view.decide("example", &request(spec.clone()), 1).is_ok());
        for variant in [
            provider.fixture_spec(view.input_digest.clone(), 120),
            provider.live_spec(&digest(b"another image"), 120)?,
            ReportSpec {
                command_digest: digest(b"unexpected command"),
                ..spec.clone()
            },
            ReportSpec {
                memory_bytes: 1024,
                ..spec.clone()
            },
        ] {
            assert!(view.decide("example", &request(variant), 1).is_err());
        }
        view.state = State::ExecutionUnknown;
        view.spec = Some(spec);
        view.lease_id = "lease".into();
        view.execution_key = "execute".into();
        view.worker_attempt = "worker".into();
        let completion = |output: Vec<u8>| ReportCommand {
            schedule_id: "close".into(),
            occurrence_sequence: 1,
            expected_version: 1,
            command_id: "finish".into(),
            action: Some(Action::CompleteReport(CompleteReport {
                lease_id: view.lease_id.clone(),
                execution_key: view.execution_key.clone(),
                worker_attempt: view.worker_attempt.clone(),
                receipt_ref: "verified".into(),
                result_ref: digest(&output),
                output,
                exit_verified: true,
                truncated: false,
                handle: "handle".into(),
            })),
        };
        assert!(
            view.decide("example", &completion(b"unrelated output".to_vec()), 10)
                .is_err()
        );
        assert!(
            view.decide("example", &completion(provider.live_output(&view.input_digest)), 10)
                .is_ok()
        );
    }
    Ok(())
}

#[tokio::test]
async fn cleanup_reconciles_the_original_delete_and_surfaces_terminal_failure() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let js = server.jetstream().await;
    let request = LiveRequest {
        provider: Provider::Kubernetes,
        schedule_id: "close".into(),
        source_sequence: 3,
        due_at: "2027-01-15T08:00:00Z".into(),
        registry_port: 5000,
        image_digest: digest(b"report"),
    };
    let run = Run {
        store: ReportStore::open(server.client().await, "example", 1).await?,
        client: SandboxClient::from_client(server.client().await),
        request: &request,
        evidence: js
            .create_stream(Config {
                name: EVIDENCE.into(),
                subjects: vec![LIFECYCLE.into()],
                ..Default::default()
            })
            .await?,
        js,
    };
    let spec = request.provider.live_spec(&request.image_digest, 120)?;
    let view = ReportView {
        state: State::Completed,
        operation_id: operation_id("example", "close", 1, &spec),
        spec: Some(spec),
        lease_id: digest(b"original"),
        ..ReportView::default()
    };
    let grant = LeaseGranted {
        lease_id: LeaseId::new("original"),
        provider: request.provider.kind(),
        sandbox_id: "report".into(),
        evidence_subject: "sandbox.evidence.original.>".into(),
        deadline: SystemTime::now(),
        created: LeaseCreation::Created,
        capabilities: vec![],
        entity_id: None,
        operation_id: None,
    };
    let id = OperationId::new(digest(format!("delete/{}", view.operation_id).as_bytes()))?;
    let mut requests = client.subscribe("sandbox.>").await?;
    confirm_subscribed(&client).await?;
    let mut record: OperationRecord = serde_json::from_value(serde_json::json!({
        "id": id, "tenant": "example", "target": grant.lease_id, "kind": "delete",
        "state": "failed", "request_fingerprint": "delete", "requested_at": SystemTime::UNIX_EPOCH
    }))?;
    for (missing, state, result) in [
        (true, OperationState::Failed, None),
        (false, OperationState::Failed, None),
        (false, OperationState::Canceled, None),
        (false, OperationState::Expired, None),
        (false, OperationState::Succeeded, Some(OperationResult::Unsupported)),
        (false, OperationState::Queued, None),
        (false, OperationState::Running, None),
        (false, OperationState::Succeeded, Some(OperationResult::Deleted)),
    ] {
        record.state = state;
        record.result = result;
        let broker = async {
            if missing {
                let lookup = requests.next().await.context("missing initial lookup")?;
                assert_eq!(lookup.subject.as_str(), "sandbox.operation.get");
                let reply = serde_json::to_vec(&GetOperationResponse::NotFound)?;
                client
                    .publish(lookup.reply.context("lookup inbox")?, reply.into())
                    .await?;
                let delete = requests.next().await.context("missing delete")?;
                let request: DeleteLeaseRequest = serde_json::from_slice(&delete.payload)?;
                assert_eq!(request.operation_id.as_ref(), Some(&id));
                assert_eq!(request.lease_id, grant.lease_id);
                assert_eq!(request.tenant, record.tenant);
                let reply = DeleteLeaseResponse::Deleted {
                    operation_id: Some(id.clone()),
                };
                client
                    .publish(
                        delete.reply.context("delete inbox")?,
                        serde_json::to_vec(&reply)?.into(),
                    )
                    .await?;
            }
            let lookup = requests.next().await.context("missing retained lookup")?;
            assert_eq!(lookup.subject.as_str(), "sandbox.operation.get");
            let request: GetOperationRequest = serde_json::from_slice(&lookup.payload)?;
            assert_eq!(request.operation_id, id);
            assert_eq!(request.tenant, record.tenant);
            let reply = GetOperationResponse::Found {
                operation: Box::new(record.clone()),
            };
            client
                .publish(
                    lookup.reply.context("operation inbox")?,
                    serde_json::to_vec(&reply)?.into(),
                )
                .await?;
            Ok::<_, anyhow::Error>(())
        };
        let (outcome, served) = timeout(Duration::from_secs(10), async {
            tokio::join!(run.cleanup(&view, &grant), broker)
        })
        .await?;
        served?;
        if record.result == Some(OperationResult::Deleted) {
            assert_eq!(outcome?, Some(digest(&serde_json::to_vec(&record)?)));
        } else if state.is_terminal() {
            let failure = outcome.err().context("terminal delete must surface a cleanup error")?;
            assert!(failure.to_string().contains("report cleanup unresolved"));
        } else {
            assert_eq!(outcome?, None);
        }
    }
    Ok(())
}

#[tokio::test]
async fn buffered_lifecycle_requires_the_original_sandbox_and_complete_output() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let evidence = js
        .create_stream(Config {
            name: EVIDENCE.into(),
            subjects: vec![LIFECYCLE.into()],
            ..Default::default()
        })
        .await?;
    let request = LiveRequest {
        provider: Provider::WasmCloud,
        schedule_id: "close".into(),
        source_sequence: 3,
        due_at: "2027-01-15T08:00:00Z".into(),
        registry_port: 5000,
        image_digest: digest(b"guest"),
    };
    let run = Run {
        store: ReportStore::open(server.client().await, "example", 1).await?,
        request: &request,
        client: SandboxClient::from_client(server.client().await),
        js,
        evidence,
    };
    let input = request.provider.live_digest(&request.image_digest);
    for scenario in ["complete", "truncated", "cancelled", "different"] {
        let grant = LeaseGranted {
            lease_id: LeaseId::new(scenario),
            provider: ProviderKind::Wasmcloud,
            sandbox_id: "original".into(),
            evidence_subject: format!("sandbox.evidence.{scenario}.>"),
            deadline: SystemTime::now(),
            created: LeaseCreation::Created,
            capabilities: vec![],
            entity_id: None,
            operation_id: None,
        };
        let sandbox_id = SandboxId::new("original")?;
        let mut output = String::from_utf8(request.provider.live_output(&input))?;
        if scenario == "truncated" {
            output.pop();
        }
        let terminal = match scenario {
            "different" => LifecycleEvent::Completed {
                sandbox_id: SandboxId::new("other")?,
            },
            "cancelled" => LifecycleEvent::Cancelled {
                sandbox_id: sandbox_id.clone(),
            },
            _ => LifecycleEvent::Completed {
                sandbox_id: sandbox_id.clone(),
            },
        };
        for event in [
            LifecycleEvent::Started { sandbox_id },
            LifecycleEvent::Output {
                stream: OutputStream::Stdout,
                text: output,
            },
            LifecycleEvent::Output {
                stream: OutputStream::Stderr,
                text: "warn line\n".into(),
            },
            terminal,
        ] {
            run.js
                .publish(
                    format!("sandbox.evidence.{scenario}.lifecycle"),
                    serde_json::to_vec(&event)?.into(),
                )
                .await?
                .await?;
        }
        let outcome = timeout(Duration::from_secs(5), run.wasm_completion(&grant, &input)).await?;
        assert_eq!(outcome.is_ok(), scenario == "complete");
    }
    Ok(())
}
