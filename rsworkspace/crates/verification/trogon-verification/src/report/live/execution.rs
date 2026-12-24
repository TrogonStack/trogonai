use std::time::{Duration, SystemTime};

use anyhow::{Result, bail, ensure};
use async_nats::jetstream::{message::PublishMessage, stream::RawMessageErrorKind};
use tokio::time::{sleep, timeout};
use trogon_sandbox_client::CommandOptions;
use trogon_sandbox_contract::{
    CommandDeadline, ExecutionId, LeaseGranted, LifecycleEvent, OutputStream, PollCommandResponse, StdinMode,
};

use super::Run;
use crate::{
    now,
    report::{
        Provider, ReportView,
        constants::{EVIDENCE, OUTPUT_LIMIT},
        digest, present,
    },
    wire::{CompleteReport, FailReport, report_command::Action},
};

pub(super) struct Completion {
    output: Option<Vec<u8>>,
    pub(super) receipt: String,
    handle: String,
}

impl Run<'_> {
    pub(super) async fn execution(&self, view: &ReportView, grant: &LeaseGranted, launch: bool) -> Result<Action> {
        let done = timeout(Duration::from_secs(90), async {
            match self.request.provider {
                Provider::WasmCloud => self.wasm_completion(grant, &view.input_digest).await,
                Provider::Kubernetes => self.kubernetes_completion(view, grant, launch).await,
            }
        })
        .await??;
        let Some(output) = done.output else {
            return Ok(Action::FailReport(FailReport {
                phase: "execute".into(),
                key: view.execution_key.clone(),
                reason: "provider_terminal_failure".into(),
                failure_ref: done.receipt,
                conclusive: true,
                effect_possible: false,
            }));
        };
        Ok(Action::CompleteReport(CompleteReport {
            lease_id: view.lease_id.clone(),
            execution_key: view.execution_key.clone(),
            worker_attempt: view.worker_attempt.clone(),
            receipt_ref: done.receipt,
            handle: done.handle,
            result_ref: digest(&output),
            output,
            exit_verified: true,
            truncated: false,
        }))
    }

    pub(super) async fn wasm_completion(&self, grant: &LeaseGranted, input: &str) -> Result<Completion> {
        let subject = format!("sandbox.evidence.{}.lifecycle", grant.lease_id.as_str());
        let mut cursor = 1;
        let mut output = Vec::new();
        let mut started = false;
        let mut diagnostic_seen = false;
        loop {
            let message = match self.evidence.get_first_raw_message_by_subject(&subject, cursor).await {
                Ok(message) => message,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {
                    sleep(Duration::from_millis(200)).await;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            ensure!(
                message.subject.as_str() == subject && message.sequence >= cursor,
                "invalid evidence cursor"
            );
            cursor = message.sequence + 1;
            let event: LifecycleEvent = serde_json::from_slice(&message.payload)?;
            let receipt = digest(&serde_json::to_vec(&(&subject, message.sequence, &event))?);
            match event {
                LifecycleEvent::Started { sandbox_id } => {
                    ensure!(
                        !started && sandbox_id.as_str() == grant.sandbox_id,
                        "unexpected workload"
                    );
                    started = true;
                }
                LifecycleEvent::Output {
                    stream: OutputStream::Stdout,
                    text,
                } => {
                    ensure!(
                        started && (output.len() + text.len()) as u64 <= OUTPUT_LIMIT,
                        "invalid output"
                    );
                    output.extend_from_slice(text.as_bytes());
                }
                LifecycleEvent::Output {
                    stream: OutputStream::Stderr,
                    text,
                } => {
                    ensure!(
                        started && !diagnostic_seen && text == "warn line\n",
                        "unexpected guest diagnostic"
                    );
                    diagnostic_seen = true;
                }
                LifecycleEvent::Completed { sandbox_id } => {
                    ensure!(
                        started
                            && diagnostic_seen
                            && sandbox_id.as_str() == grant.sandbox_id
                            && output == Provider::WasmCloud.live_output(input),
                        "unverified guest output"
                    );
                    return Ok(Completion {
                        output: Some(output),
                        receipt,
                        handle: String::new(),
                    });
                }
                LifecycleEvent::Failed { sandbox_id, .. } | LifecycleEvent::Cancelled { sandbox_id } => {
                    ensure!(
                        started && sandbox_id.as_str() == grant.sandbox_id,
                        "unexpected terminal workload"
                    );
                    // An invoke timeout can outlive its host connection. A terminal worker
                    // event alone cannot establish that the guest stopped.
                    bail!("unconfirmed wasmCloud execution");
                }
                _ => {}
            }
        }
    }

    async fn kubernetes_completion(&self, view: &ReportView, grant: &LeaseGranted, launch: bool) -> Result<Completion> {
        let subject = format!("trogonai.report.v1.handle.{}", view.execution_key);
        if launch {
            ensure!(
                now()? < view.spec()?.deadline && SystemTime::now() < grant.deadline,
                "launch deadline passed"
            );
            let handle = self
                .client
                .run_command_detached(
                    &grant.lease_id,
                    self.request.provider.command(&self.request.image_digest),
                    CommandOptions {
                        timeout_seconds: 30,
                        ..Default::default()
                    },
                    StdinMode::Closed,
                    CommandDeadline::Timeout,
                )
                .await?;
            let proposal = PublishMessage::build()
                .expected_stream(EVIDENCE)
                .expected_last_subject_sequence(0)
                .payload(serde_json::to_vec(&handle)?.into());
            let ack = self.js.send_publish(subject.clone(), proposal).await?.await?;
            ensure!(ack.stream == EVIDENCE && !ack.duplicate, "uncommitted execution handle");
        }
        let record = self.evidence.get_last_raw_message_by_subject(&subject).await?;
        ensure!(
            record.subject.as_str() == subject
                && record
                    .headers
                    .get("Nats-Expected-Last-Subject-Sequence")
                    .is_some_and(|header| header.as_str() == "0"),
            "unfenced execution handle"
        );
        let handle: ExecutionId = serde_json::from_slice(&record.payload)?;
        ensure!(present(handle.as_str()), "missing execution handle");
        loop {
            match self.client.poll_command(&grant.lease_id, &handle).await? {
                PollCommandResponse::Running => sleep(Duration::from_millis(250)).await,
                PollCommandResponse::Completed(result) => {
                    let receipt = digest(&serde_json::to_vec(&(&grant.lease_id, &handle, &result))?);
                    let valid = result.exit_code == 0
                        && result.timed_out.is_within_deadline()
                        && result.truncated.is_complete()
                        && result.stderr.is_empty()
                        && result.stdout == Provider::Kubernetes.live_output(&view.input_digest);
                    return Ok(Completion {
                        output: valid.then_some(result.stdout),
                        receipt,
                        handle: handle.to_string(),
                    });
                }
                _ => bail!("unresolved execution"),
            }
        }
    }
}
