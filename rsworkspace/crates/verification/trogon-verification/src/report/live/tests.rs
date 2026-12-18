use std::time::{Duration, SystemTime};

use anyhow::Result;
use async_nats::jetstream::stream::Config;
use tokio::time::timeout;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_client::SandboxClient;
use trogon_sandbox_contract::{
    LeaseCreation, LeaseGranted, LeaseId, LifecycleEvent, OutputStream, ProviderKind, SandboxId,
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

#[test]
fn schedule_source_must_match_the_occurrence_not_just_the_subject() {
    let request = LiveRequest {
        schedule_id: "report".into(),
        due_at: "2026-01-01T00:00:00Z".into(),
        provider: Provider::Kubernetes,
        image_digest: digest(b"image"),
        registry_port: 2048,
        source_sequence: 3,
    };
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
