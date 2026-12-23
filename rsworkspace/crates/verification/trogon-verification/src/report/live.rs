//! A single scheduled report, with effects fenced by fresh journal receipts.
//! The operator supplies the accepted schedule and image through a trusted, local request.
mod broker;
mod execution;
mod profile;
#[cfg(test)]
mod tests;

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self,
    consumer::{AckPolicy, pull},
    stream::{Config, DiscardPolicy, StorageType, Stream},
};
use chrono::DateTime;
use futures_util::StreamExt;
use prost::Message;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use trogon_sandbox_client::SandboxClient;
use uuid::Uuid;

use crate::{
    now, valid_token,
    wire::{
        ConfirmReportCleanup, FlagUnknownRun, ReportCommand, RequestReportCommand, RequestReportRun,
        report_command::Action,
    },
};

use super::{
    Delivery, Provider, RecordedSlot, ReportStore, ReportView, Role, State,
    constants::{EVIDENCE, HANDLE, LIFECYCLE},
    digest, execution_key, operation_id,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveRequest {
    pub schedule_id: String,
    pub due_at: String,
    pub provider: Provider,
    pub image_digest: String,
    pub registry_port: u16,
    pub source_sequence: u64,
}

#[derive(Serialize)]
pub struct LiveResult {
    pub report_incarnation: String,
    pub schedule_id: String,
    pub occurrence_sequence: u64,
    pub view: ReportView,
}

// Read-only projection of scheduler/schedules/v1/schedule_occurrence_recorded.proto.
// The adapter also decodes the original Edition 2024 message with the generated Scheduler client.
#[derive(Message)]
struct ScheduleOccurrenceRecorded {
    #[prost(string, tag = "1")]
    schedule_id: String,
    #[prost(uint64, tag = "2")]
    sequence: u64,
    #[prost(message, optional, tag = "3")]
    occurrence_at: Option<Instant>,
    #[prost(message, optional, tag = "4")]
    recorded_at: Option<Instant>,
    #[prost(bool, tag = "5")]
    expired: bool,
}

#[derive(Clone, Message)]
struct Instant {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

impl LiveRequest {
    /// The subject Scheduler records this schedule's events on, which ends in
    /// the id's UUID as 32 hex digits. Only the spelling Scheduler writes is
    /// accepted, because `verify_source` compares the id as text.
    fn source_subject(&self) -> Result<String> {
        let id = self
            .schedule_id
            .strip_prefix("schedule_")
            .and_then(|id| {
                Uuid::try_parse(id)
                    .ok()
                    .filter(|uuid| uuid.hyphenated().to_string() == id)
            })
            .context("invalid live report schedule")?;
        Ok(format!("scheduler.schedules.events.{}", id.simple()))
    }

    fn verify_source(&self, bytes: &[u8]) -> Result<()> {
        let event = ScheduleOccurrenceRecorded::decode(bytes)?;
        let due = DateTime::parse_from_rfc3339(&self.due_at)?;
        let at = event.occurrence_at.context("missing due instant")?;
        ensure!(
            event.schedule_id == self.schedule_id
                && event.sequence == 1
                && event.recorded_at.is_some()
                && !event.expired
                && at.seconds == due.timestamp()
                && u32::try_from(at.nanos)? == due.timestamp_subsec_nanos(),
            "Scheduler occurrence does not match this report"
        );
        Ok(())
    }
}

struct Run<'a> {
    store: ReportStore,
    request: &'a LiveRequest,
    client: SandboxClient,
    js: jetstream::Context,
    evidence: Stream,
}

pub async fn run_live(client: async_nats::Client, app: &str, request: &LiveRequest) -> Result<LiveResult> {
    timeout(Duration::from_secs(5), client.flush()).await??;
    let info = client.try_server_info().context("no NATS server identity")?;
    ensure!(
        valid_token(app) && info.host == "127.0.0.1" && info.server_name == format!("verification-live-{app}"),
        "live reports require the disposable loopback NATS server"
    );
    ensure!(
        valid_token(&request.schedule_id)
            && request.source_subject().is_ok()
            && request.source_sequence > 0
            && request.registry_port >= 1024,
        "invalid live report request"
    );
    request.provider.live_spec(&request.image_digest, now()?)?;
    let js = jetstream::new(client.clone());
    let evidence = js
        .get_or_create_stream(Config {
            name: EVIDENCE.into(),
            subjects: vec![LIFECYCLE.into(), HANDLE.into()],
            storage: StorageType::File,
            max_bytes: 32 << 20,
            discard: DiscardPolicy::New,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await?;
    let config = &evidence.cached_info().config;
    ensure!(
        config.subjects == [LIFECYCLE, HANDLE]
            && config.deny_delete
            && config.deny_purge
            && config.discard == DiscardPolicy::New
            && config.max_age.is_zero()
            && config.max_messages_per_subject <= 0
            && !config.no_ack
            && !config.allow_rollup
            && !config.allow_message_ttl
            && config.subject_transform.is_none()
            && config.sources.is_none()
            && config.mirror.is_none(),
        "unsafe provider evidence stream"
    );
    let run = Run {
        store: ReportStore::open(client.clone(), app, 1).await?,
        client: SandboxClient::from_client(client),
        request,
        js,
        evidence,
    };
    let view = run.advance().await?;
    Ok(LiveResult {
        report_incarnation: run.store.incarnation(),
        schedule_id: request.schedule_id.clone(),
        occurrence_sequence: 1,
        view,
    })
}

impl Run<'_> {
    async fn view(&self) -> Result<ReportView> {
        self.store.view(&self.request.schedule_id, 1).await
    }

    async fn ingest(&self) -> Result<()> {
        let app = &self.store.application;
        let request = self.request;
        let provider = request.provider;
        let destination = provider.destination(app);
        let source = self
            .js
            .get_stream("SCHEDULER_EVENTS")
            .await?
            .get_raw_message(request.source_sequence)
            .await?;
        let mut types = source.headers.get_all("Trogon-Event-Type");
        let is_occurrence = types
            .next()
            .is_some_and(|v| v.as_str() == "trogonai.scheduler.schedules.v1.ScheduleOccurrenceRecorded");
        ensure!(
            source.subject.as_str() == request.source_subject()? && is_occurrence && types.next().is_none(),
            "wrong Scheduler source"
        );
        request.verify_source(&source.payload)?;
        let slot = RecordedSlot {
            schedule_id: request.schedule_id.clone(),
            sequence: 1,
            due_at: request.due_at.clone(),
            expired: false,
            source_event: format!("scheduler/{}/{}", request.source_sequence, digest(&source.payload)),
            fixed_input_digest: provider.live_digest(&request.image_digest),
            destination: destination.clone(),
        };
        let stream = self.js.get_stream("T3CODE_DUE").await?;
        let name = format!("report_{app}_{}", provider.name());
        let consumer = stream
            .get_or_create_consumer(
                &name,
                pull::Config {
                    durable_name: Some(name.clone()),
                    filter_subject: destination,
                    ack_policy: AckPolicy::Explicit,
                    ..Default::default()
                },
            )
            .await?;
        let mut messages = consumer.messages().await?;
        let message = timeout(Duration::from_secs(30), messages.next())
            .await?
            .context("expected a Scheduler delivery")??;
        ensure!(
            matches!(
                self.store.consume(&message, &slot, now()?).await?,
                Delivery::Recorded(_)
            ),
            "live delivery quarantined"
        );
        Ok(())
    }

    /// Only the process which appended this intent may make its external call.
    async fn submit(&self, view: &ReportView, role: Role, action: Action) -> Result<bool> {
        let mut command = ReportCommand {
            schedule_id: self.request.schedule_id.clone(),
            occurrence_sequence: 1,
            expected_version: view.version,
            command_id: String::new(),
            action: Some(action),
        };
        command.command_id = format!("live_{}", digest(&command.encode_to_vec()));
        let receipt = self.store.submit(role, now()?, &command).await?;
        ensure!(receipt.refusal.is_none(), "live report command refused");
        Ok(!receipt.recovered)
    }

    async fn unresolved(&self, view: &ReportView, reason: &str) -> Result<ReportView> {
        if matches!(view.state, State::Creating | State::Executing) {
            let (phase, key) = view.phase()?;
            self.submit(
                view,
                Role::Reconciler,
                Action::FlagUnknownRun(FlagUnknownRun {
                    phase: phase.into(),
                    key: key.into(),
                    diagnostic_ref: reason.into(),
                }),
            )
            .await?;
        }
        self.view().await
    }

    async fn advance(&self) -> Result<ReportView> {
        let mut view = self.view().await?;
        if view.state == State::Absent {
            self.ingest().await?;
            view = self.view().await?;
        }
        let provider = self.request.provider;
        ensure!(
            view.policy_ref == provider.live_policy()
                && view.input_digest == provider.live_digest(&self.request.image_digest)
                && view.due_at == self.request.due_at
                && view
                    .source_event
                    .starts_with(&format!("scheduler/{}/", self.request.source_sequence)),
            "live request disagrees with recorded occurrence"
        );
        let mut create = false;
        if view.state == State::Recorded {
            let spec = provider.live_spec(&self.request.image_digest, now()? + 240)?;
            let operation_id = operation_id(&self.store.application, &self.request.schedule_id, 1, &spec);
            create = self
                .submit(
                    &view,
                    Role::Planner,
                    Action::RequestReportRun(RequestReportRun {
                        operation_id,
                        spec: Some(spec),
                    }),
                )
                .await?;
            view = self.view().await?;
        }
        if matches!(view.state, State::Completed | State::Failed) && !view.cleanup_pending() {
            return Ok(view);
        }
        let Some(allocation) = self.allocation(&view, create).await? else {
            return self.unresolved(&view, "broker_operation_pending").await;
        };
        if matches!(view.state, State::Creating | State::CreationUnknown) {
            self.submit(
                &view,
                Role::Adapter,
                Action::BindReportLease(allocation.binding.clone()),
            )
            .await?;
            view = self.view().await?;
        }
        ensure!(
            view.lease_id == allocation.binding.lease_id && view.worker_attempt == allocation.binding.worker_attempt,
            "retained lease disagrees with broker"
        );
        let mut launch = false;
        if view.state == State::Ready {
            let command_digest = view.spec()?.command_digest.clone();
            launch = self
                .submit(
                    &view,
                    Role::Adapter,
                    Action::RequestReportCommand(RequestReportCommand {
                        lease_id: view.lease_id.clone(),
                        execution_key: execution_key(&view.operation_id, &view.lease_id, &command_digest),
                        command_digest,
                    }),
                )
                .await?;
            view = self.view().await?;
        }
        if matches!(view.state, State::Executing | State::ExecutionUnknown) {
            let action = match self.execution(&view, &allocation.grant, launch).await {
                Ok(action) => action,
                Err(_) => return self.unresolved(&view, "unverified_execution").await,
            };
            self.submit(&view, Role::Reconciler, action).await?;
            view = self.view().await?;
        }
        if view.cleanup_pending()
            && let Some(receipt_ref) = self.cleanup(&view, &allocation.grant).await?
        {
            self.submit(
                &view,
                Role::Reconciler,
                Action::ConfirmReportCleanup(ConfirmReportCleanup {
                    lease_id: view.lease_id.clone(),
                    worker_attempt: view.worker_attempt.clone(),
                    receipt_ref,
                }),
            )
            .await?;
        }
        self.view().await
    }
}
