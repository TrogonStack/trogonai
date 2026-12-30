//! The `AttachmentImports` process manager (ADR#0108, section 9).
//!
//! It records each step on `BOARD_REACTORS` under `{board}.attachment_imports`
//! before issuing the Files command, keeps the tenant-wide index of retry
//! floors, and settles attachments from `GetFileImport` answers only. Files
//! events are wake-ups, never the source of an outcome.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, pull};
use async_nats::jetstream::{AckKind, Message};
use board_domain::reactor::{Pending, ReactorDecideError, StepCommand, StepOutcome};
use board_domain::thread::{
    Attachment, AttachmentSettleOutcome, RetryAttachmentOutcome, ThreadAction, ThreadCommand, ThreadError, ThreadEvent,
};
use buffa::{MessageField, MessageName};
use futures_util::StreamExt;
use trogon_decider::{EventData, EventDecode};
use trogon_files_domain::domain::{FileImportId, ProviderFileRef, RequesterRef, TenantAccount};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogonai_board_threads_proto::threads::ThreadChangeCase;
use trogonai_board_threads_proto::threads::v1::__buffa::oneof::attachment::Source;
use trogonai_board_threads_proto::threads::v1::AttachmentAvailability;
use trogonai_identity_proto::trogonai::files::types::v1alpha1::ClaimCheck;
use trogonai_proto::files::imports::v1alpha1::{
    __buffa::oneof::file_import_status::Kind as StatusKind, GetFileImportRequest, GetFileImportResponse, ImportFile,
    RetryFileImport,
};
use uuid::Uuid;

mod client;
mod constants;
mod index;

#[cfg(test)]
mod tests;

use client::{ConfiguredConnectionResolver, InvalidFilesRequestError, NatsFileImportClient, is_terminal_failure};
pub(crate) use client::{SharedConnectionResolver, SharedFileImportClient};
use constants::{
    ACTOR, ATTEMPT_LEASE, BOARD_TRIGGER_CONSUMER, CONNECTION_ID_ENV, CONNECTION_PROJECT_ENV, EVENT_BATCH, EVENT_PAUSE,
    EVENT_POLL, EVENT_WAIT, FILES_EVENT_STREAM, FILES_EVENT_SUBJECT_PREFIX, FILES_PRINCIPAL_ENV, FILES_WAKE_CONSUMER,
    SWEEP_INTERVAL, WAKE_MAX_ACK_PENDING,
};
use index::{AttachmentIndex, IndexEntry, IndexFailure, IndexKey, IndexScan, scan_error};

/// One tenant's attachment import process manager.
#[derive(Clone)]
pub struct AttachmentImports {
    store: crate::Store,
    reactor: crate::reactors::ProcessManager,
    index: AttachmentIndex,
    files: SharedFileImportClient,
    connections: SharedConnectionResolver,
    tenant: TenantAccount,
    attempt_lease: Duration,
}

/// The attachment one settle command addresses.
pub(crate) struct AttachmentSettle<'a> {
    pub(crate) board: &'a str,
    pub(crate) thread: &'a str,
    pub(crate) message: &'a str,
    pub(crate) attachment: &'a str,
    pub(crate) file_import_id: &'a str,
    pub(crate) attempt: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettleProgress {
    Settled,
    Pending,
    Terminal,
}

async fn follow(what: &str, pass: impl AsyncFn() -> Result<()>) {
    loop {
        if let Err(error) = pass().await {
            tracing::warn!(%error, what, "attachment import events will be read again");
        }
        tokio::time::sleep(EVENT_PAUSE).await;
    }
}

impl AttachmentImports {
    /// Opens the production process manager when the deployment configured
    /// the Files principal or connection. Returns `None` without creating
    /// reactor or index state when Files is not configured.
    pub async fn open(store: &crate::Store, env: &impl ReadEnv) -> Result<Option<Self>> {
        let enabled = env.var(FILES_PRINCIPAL_ENV).is_ok()
            || env.var(CONNECTION_PROJECT_ENV).is_ok()
            || env.var(CONNECTION_ID_ENV).is_ok();
        if !enabled {
            return Ok(None);
        }
        let tenant = TenantAccount::new(store.parent())?;
        let connections = Arc::new(ConfiguredConnectionResolver::from_env(env)?);
        if !connections.is_configured() {
            anyhow::bail!(
                "{CONNECTION_PROJECT_ENV} and {CONNECTION_ID_ENV} must be set when Files imports are enabled"
            );
        }
        let files = Arc::new(NatsFileImportClient::from_env(store.tenant_store().js.client(), env)?);
        Ok(Some(
            Box::pin(Self::open_with(store, tenant, files, connections)).await?,
        ))
    }

    /// Opens the process manager over supplied clients, for tests.
    pub(crate) async fn open_with(
        store: &crate::Store,
        tenant: TenantAccount,
        files: SharedFileImportClient,
        connections: SharedConnectionResolver,
    ) -> Result<Self> {
        let tenant_store = store.tenant_store();
        let reactor =
            crate::reactors::ProcessManager::open(tenant_store, crate::reactors::ReactorKind::AttachmentImports)
                .await?;
        let index = AttachmentIndex::open(&tenant_store.js).await?;
        Ok(Self {
            store: store.clone(),
            reactor,
            index,
            files,
            connections,
            tenant,
            attempt_lease: ATTEMPT_LEASE,
        })
    }

    /// Step 1: a Board event recorded a new provider attachment. Records the
    /// step before `ImportFile`, then queries and settles it.
    pub(crate) async fn attachment_recorded(
        &self,
        board: &str,
        thread: &str,
        message: &str,
        attachment: &Attachment,
    ) -> Result<()> {
        if !self.store.is_tenant_local_board(board) || !is_new_provider_attachment(attachment) {
            return Ok(());
        }
        let Some(current) = self.attachment(board, thread, message, &attachment.id).await? else {
            return Ok(());
        };
        if !is_new_provider_attachment(&current) {
            return Ok(());
        }
        let file_import_id = self.file_import_id(&current)?;
        self.run_import_step(board, thread, message, &current.id, file_import_id.as_str())
            .await
    }

    /// Step 2: Board accepted `RetryAttachment`. The first query chooses the
    /// floor the retry command carries.
    pub(crate) async fn retry_requested(
        &self,
        board: &str,
        thread: &str,
        message: &str,
        attachment: &Attachment,
    ) -> Result<()> {
        if !self.store.is_tenant_local_board(board) || !is_provider(attachment) {
            return Ok(());
        }
        let Some(current) = self.attachment(board, thread, message, &attachment.id).await? else {
            return Ok(());
        };
        if availability(&current) != Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING)
            || current.retry_floor == 0
        {
            return Ok(());
        }
        let file_import_id = self.file_import_id(&current)?;
        let step = format!("{file_import_id}.retry.{}", current.retry_floor);
        self.run_retry_step(board, thread, message, &current.id, &step).await
    }

    /// Follows Board and Files events until the process stops, and walks the index now and then.
    pub async fn run(&self) {
        let recorded = follow("attachment import triggers", async || {
            self.drain_board_events(EVENT_WAIT).await
        });
        let outcomes = follow("attachment import outcomes", async || self.wake(EVENT_WAIT).await);
        let sweep = async {
            let mut clock = tokio::time::interval(SWEEP_INTERVAL);
            clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                clock.tick().await;
                if let Err(error) = self.reconcile().await {
                    tracing::warn!(%error, "attachment import reconciliation will retry");
                }
            }
        };
        tokio::join!(recorded, outcomes, sweep);
    }

    /// Reconcile walks the whole index, then resumes steps whose outcome is
    /// still open. A missing Files event cannot strand an entry.
    pub async fn reconcile(&self) -> Result<()> {
        self.drain_board_events(EVENT_POLL).await?;
        let IndexScan { entries, mut failures } = self.index.scan(None).await?;
        for (key, _, entry) in entries {
            if !self.store.is_tenant_local_board(&key.board) {
                continue;
            }
            if let Err(error) = self.reconcile_entry(&key, entry).await {
                tracing::warn!(board = %key.board, attachment = %key.attachment, %error, "attachment import reconcile entry will retry");
                failures.push(IndexFailure { key, error });
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(scan_error("attachment import reconcile failed", &failures))
        }
    }

    /// Consumes Files outcome events as wake-ups. Every answer still comes
    /// from `GetFileImport`.
    pub(crate) async fn wake(&self, wait: Duration) -> Result<()> {
        let stream = match self.store.tenant_store().js.get_stream(FILES_EVENT_STREAM).await {
            Ok(stream) => stream,
            Err(_) => return Ok(()),
        };
        let consumer = stream
            .get_or_create_consumer(
                FILES_WAKE_CONSUMER,
                pull::Config {
                    durable_name: Some(FILES_WAKE_CONSUMER.to_owned()),
                    filter_subject: format!("{FILES_EVENT_SUBJECT_PREFIX}.>"),
                    ack_policy: AckPolicy::Explicit,
                    deliver_policy: DeliverPolicy::All,
                    max_ack_pending: WAKE_MAX_ACK_PENDING,
                    ..Default::default()
                },
            )
            .await?;
        let mut batch = consumer
            .fetch()
            .max_messages(EVENT_BATCH)
            .expires(wait)
            .messages()
            .await?;
        while let Some(message) = batch.next().await {
            let message = message.map_err(|error| anyhow::anyhow!(error.to_string()))?;
            let processed = self.wake_message(&message).await;
            match processed {
                Ok(()) => message
                    .ack()
                    .await
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?,
                Err(error) => {
                    tracing::warn!(%error, "attachment import wake-up will be redelivered");
                    message
                        .ack_with(AckKind::Nak(Some(std::time::Duration::from_secs(1))))
                        .await
                        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                }
            }
        }
        Ok(())
    }

    async fn wake_message(&self, message: &Message) -> Result<()> {
        let event_type = message
            .headers
            .as_ref()
            .and_then(|headers| headers.get(trogon_decider_nats::TROGON_EVENT_TYPE))
            .map(|value| value.as_str())
            .unwrap_or_default();
        if event_type != trogonai_proto::files::imports::v1alpha1::FileStored::FULL_NAME
            && event_type != trogonai_proto::files::imports::v1alpha1::FileFetchFailed::FULL_NAME
        {
            return Ok(());
        }
        let file_import_id = message
            .subject
            .as_str()
            .rsplit('.')
            .next()
            .context("Files event subject has no import id")?;
        if let Err(error) = FileImportId::parse(file_import_id) {
            tracing::warn!(%error, subject = %message.subject, "ignoring a Files event with an invalid import id");
            return Ok(());
        }
        let IndexScan { entries, mut failures } = self.index.scan(Some(file_import_id)).await?;
        for (key, _, entry) in entries {
            if !self.store.is_tenant_local_board(&key.board) {
                continue;
            }
            if let Err(error) = self.settle_from_query(&key, entry.floor).await {
                tracing::warn!(board = %key.board, attachment = %key.attachment, %error, "attachment import wake entry will retry");
                failures.push(IndexFailure { key, error });
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(scan_error("attachment import wake failed", &failures))
        }
    }

    async fn reconcile_entry(&self, key: &IndexKey, entry: IndexEntry) -> Result<()> {
        if !self.store.is_tenant_local_board(&key.board) {
            return Ok(());
        }
        let Some((thread, message, attachment)) = self.locate(key).await? else {
            self.index.delete_current(key).await?;
            return Ok(());
        };
        if !is_provider(&attachment) {
            self.index.delete_current(key).await?;
            return Ok(());
        }
        if availability(&attachment) == Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE) {
            self.index.delete_current(key).await?;
            return Ok(());
        }
        let lane = self.reactor.lane(&key.board, &attachment.id).await?;
        if let Some(pending) = lane.pending.as_ref() {
            self.resume_pending(&key.board, &thread, &message.id, &attachment, pending)
                .await?;
            return Ok(());
        }
        if availability(&attachment) == Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING)
            && attachment.retry_floor > 0
        {
            let step = format!("{}.retry.{}", key.file_import_id, attachment.retry_floor);
            if lane.after.as_deref() != Some(step.as_str()) {
                self.run_retry_step(&key.board, &thread, &message.id, &attachment.id, &step)
                    .await?;
                return Ok(());
            }
        }
        self.settle_from_query(key, entry.floor).await?;
        Ok(())
    }

    async fn run_import_step(
        &self,
        board: &str,
        thread: &str,
        message: &str,
        attachment: &str,
        file_import_id: &str,
    ) -> Result<()> {
        let lane = self.reactor.lane(board, attachment).await?;
        if let Some(pending) = lane.pending.as_ref().filter(|pending| pending.step == file_import_id) {
            return self
                .run_pending_import(board, thread, message, attachment, pending)
                .await;
        }
        if lane.after.as_deref() == Some(file_import_id) {
            return Ok(());
        }
        let now = crate::clock::clock_ms()?;
        let pending = Pending {
            step: file_import_id.to_owned(),
            command: StepCommand::ImportAttachment,
            command_id: import_command_id(board, message, attachment, file_import_id).to_string(),
            failures: 0,
            attempt: ulid::Ulid::generate().to_string(),
            lease_until_ms: now.saturating_add(self.attempt_lease.as_millis() as u64),
            retry_floor: None,
        };
        match self
            .reactor
            .issue(board, attachment, lane.after.as_deref(), pending.clone(), None, now)
            .await?
        {
            Ok(()) => {
                self.run_pending_import(board, thread, message, attachment, &pending)
                    .await
            }
            Err(ReactorDecideError::InFlight(other)) if other.step == pending.step => {
                self.run_pending_import(board, thread, message, attachment, &other)
                    .await
            }
            Err(ReactorDecideError::Settled(_) | ReactorDecideError::Stale) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn run_pending_import(
        &self,
        board: &str,
        thread: &str,
        message: &str,
        attachment_id: &str,
        pending: &Pending,
    ) -> Result<()> {
        let key = IndexKey::new(&pending.step, board, message, attachment_id);
        self.index.write_floor(&key, 0).await?;
        let Some(attachment) = self.attachment(board, thread, message, attachment_id).await? else {
            self.index.delete_current(&key).await?;
            return self
                .settle_step(
                    board,
                    attachment_id,
                    &pending.step,
                    StepOutcome::Skipped,
                    Some(&pending.attempt),
                )
                .await;
        };
        let source = provider_source(&attachment)?;
        let provider_ref =
            ProviderFileRef::try_from(source.r#ref.as_option().context("provider attachment has no ref")?)?;
        let file_import_id = FileImportId::parse(&pending.step)?;
        let connection = self.connections.resolve(&provider_ref).await?;
        let request = ImportFile {
            file_import_id: MessageField::some(file_import_id.to_proto()),
            provider_ref: MessageField::some(source.r#ref.as_option().cloned().unwrap_or_default()),
            location_hint: source.location.clone(),
            declared: MessageField::some(source.declared.as_option().cloned().unwrap_or_default()),
            connection: MessageField::some(connection.to_proto()),
            requester_ref: MessageField::some(requester(board, attachment_id)?.to_proto()),
        };
        let command_id = Uuid::parse_str(&pending.command_id)?;
        match self.files.import_file(command_id, request).await {
            Ok(()) => {}
            Err(error) if is_terminal_failure(&error) => {
                self.settle_step(
                    board,
                    attachment_id,
                    &pending.step,
                    StepOutcome::DeadLettered,
                    Some(&pending.attempt),
                )
                .await?;
                return Ok(());
            }
            Err(error) => return Err(error),
        }
        let progress = self.settle_from_query(&key, 0).await?;
        self.settle_step(
            board,
            attachment_id,
            &pending.step,
            if progress == SettleProgress::Terminal {
                StepOutcome::DeadLettered
            } else {
                StepOutcome::Delivered
            },
            Some(&pending.attempt),
        )
        .await
    }

    async fn run_retry_step(
        &self,
        board: &str,
        thread: &str,
        message: &str,
        attachment_id: &str,
        step: &str,
    ) -> Result<()> {
        let lane = self.reactor.lane(board, attachment_id).await?;
        if let Some(pending) = lane.pending.as_ref().filter(|pending| pending.step == step) {
            return self
                .run_pending_retry(board, thread, message, attachment_id, pending)
                .await;
        }
        if lane.after.as_deref() == Some(step) {
            return Ok(());
        }
        let Some(attachment) = self.attachment(board, thread, message, attachment_id).await? else {
            return Ok(());
        };
        if availability(&attachment) != Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING)
            || attachment.retry_floor == 0
        {
            return Ok(());
        }
        let floor = attachment.retry_floor;
        let file_import_id = step.split('.').next().context("retry step has no import id")?;
        let answer = self.query(board, attachment_id, file_import_id).await?;
        let (command, chosen_floor) = match answer.as_ref().and_then(answer_status) {
            Some(StatusKind::Stored(_)) | Some(StatusKind::Pending(_)) => (StepCommand::AwaitAttachment, floor),
            Some(StatusKind::Failed(_)) => {
                let latest = answer.as_ref().map_or(0, |answer| answer.latest_attempt);
                (
                    StepCommand::RetryAttachment,
                    if latest > floor { latest } else { floor },
                )
            }
            None => return Ok(()),
        };
        let now = crate::clock::clock_ms()?;
        let pending = Pending {
            step: step.to_owned(),
            command,
            command_id: import_command_id(board, message, attachment_id, step).to_string(),
            failures: 0,
            attempt: ulid::Ulid::generate().to_string(),
            lease_until_ms: now.saturating_add(self.attempt_lease.as_millis() as u64),
            retry_floor: Some(chosen_floor),
        };
        match self
            .reactor
            .issue(board, attachment_id, lane.after.as_deref(), pending.clone(), None, now)
            .await?
        {
            Ok(()) => {
                self.run_pending_retry(board, thread, message, attachment_id, &pending)
                    .await
            }
            Err(ReactorDecideError::InFlight(other)) if other.step == pending.step => {
                self.run_pending_retry(board, thread, message, attachment_id, &other)
                    .await
            }
            Err(ReactorDecideError::Settled(_) | ReactorDecideError::Stale) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn run_pending_retry(
        &self,
        board: &str,
        thread: &str,
        message: &str,
        attachment_id: &str,
        pending: &Pending,
    ) -> Result<()> {
        let file_import_id = pending.step.split('.').next().context("retry step has no import id")?;
        let key = IndexKey::new(file_import_id, board, message, attachment_id);
        let floor = pending.retry_floor.unwrap_or_default();
        self.index.write_floor(&key, floor).await?;
        let Some(attachment) = self.attachment(board, thread, message, attachment_id).await? else {
            self.index.delete_current(&key).await?;
            return self
                .settle_step(
                    board,
                    attachment_id,
                    &pending.step,
                    StepOutcome::Skipped,
                    Some(&pending.attempt),
                )
                .await;
        };
        let board_floor = attachment.retry_floor;
        if pending.command == StepCommand::RetryAttachment {
            let source = provider_source(&attachment)?;
            let provider_ref =
                ProviderFileRef::try_from(source.r#ref.as_option().context("provider attachment has no ref")?)?;
            let connection = self.connections.resolve(&provider_ref).await?;
            let request = RetryFileImport {
                file_import_id: MessageField::some(FileImportId::parse(file_import_id)?.to_proto()),
                requester_ref: MessageField::some(requester(board, attachment_id)?.to_proto()),
                failed_attempt: floor,
                connection: MessageField::some(connection.to_proto()),
            };
            let command_id = Uuid::parse_str(&pending.command_id)?;
            match self.files.retry_file_import(command_id, request).await {
                Ok(()) => {}
                Err(error) if is_terminal_failure(&error) => {
                    self.settle_step(
                        board,
                        attachment_id,
                        &pending.step,
                        StepOutcome::DeadLettered,
                        Some(&pending.attempt),
                    )
                    .await?;
                    self.settle_terminal_from_query(&key, board_floor).await?;
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
        let progress = self.settle_from_query(&key, floor).await?;
        self.settle_step(
            board,
            attachment_id,
            &pending.step,
            if progress == SettleProgress::Terminal {
                StepOutcome::DeadLettered
            } else {
                StepOutcome::Delivered
            },
            Some(&pending.attempt),
        )
        .await
    }

    async fn resume_pending(
        &self,
        board: &str,
        thread: &str,
        message: &str,
        attachment: &Attachment,
        pending: &Pending,
    ) -> Result<()> {
        let now = crate::clock::clock_ms()?;
        if pending.lease_until_ms > now {
            return Ok(());
        }
        let replacement = Pending {
            step: pending.step.clone(),
            command: pending.command,
            command_id: pending.command_id.clone(),
            failures: pending.failures,
            attempt: ulid::Ulid::generate().to_string(),
            lease_until_ms: now.saturating_add(self.attempt_lease.as_millis() as u64),
            retry_floor: pending.retry_floor,
        };
        let lane = self.reactor.lane(board, &attachment.id).await?;
        match self
            .reactor
            .issue(
                board,
                &attachment.id,
                lane.after.as_deref(),
                replacement.clone(),
                Some(&pending.attempt),
                now,
            )
            .await?
        {
            Ok(()) => {}
            Err(ReactorDecideError::InFlight(_) | ReactorDecideError::Settled(_) | ReactorDecideError::Stale) => {
                return Ok(());
            }
        }
        match pending.command {
            StepCommand::ImportAttachment => {
                self.run_pending_import(board, thread, message, &attachment.id, &replacement)
                    .await
            }
            StepCommand::RetryAttachment | StepCommand::AwaitAttachment => {
                self.run_pending_retry(board, thread, message, &attachment.id, &replacement)
                    .await
            }
            _ => Ok(()),
        }
    }

    async fn settle_from_query(&self, key: &IndexKey, floor: u32) -> Result<SettleProgress> {
        let floor = self
            .index
            .get(key)
            .await?
            .map_or(floor, |(_, entry)| entry.floor.max(floor));
        self.settle_from_query_at_floor(key, floor).await
    }

    /// A terminal command refusal did not open a Files attempt. Its real
    /// latest answer may still be above the floor Board guarded when the user
    /// asked for the retry, so settle against that floor rather than the
    /// chosen floor the refused command would have used.
    async fn settle_terminal_from_query(&self, key: &IndexKey, floor: u32) -> Result<SettleProgress> {
        self.settle_from_query_at_floor(key, floor).await
    }

    async fn settle_from_query_at_floor(&self, key: &IndexKey, floor: u32) -> Result<SettleProgress> {
        let Some((thread, message, _)) = self.locate(key).await? else {
            self.index.delete_current(key).await?;
            return Ok(SettleProgress::Settled);
        };
        let answer = match self.query(&key.board, &key.attachment, &key.file_import_id).await {
            Ok(Some(answer)) => answer,
            Ok(None) => return Ok(SettleProgress::Pending),
            Err(error) if is_terminal_failure(&error) => {
                tracing::warn!(board = %key.board, attachment = %key.attachment, %error, "Files refusal ended the attachment import query");
                return Ok(SettleProgress::Terminal);
            }
            Err(error) => return Err(error),
        };
        if !is_decisive(&answer, floor) {
            return Ok(SettleProgress::Pending);
        }
        let Some(status) = answer.status.as_option().and_then(|status| status.kind.as_ref()) else {
            return Ok(SettleProgress::Pending);
        };
        match status {
            StatusKind::Stored(stored) => {
                let outcome = self
                    .store
                    .link_attachment_file(
                        AttachmentSettle {
                            board: &key.board,
                            thread: &thread,
                            message: &message.id,
                            attachment: &key.attachment,
                            file_import_id: &key.file_import_id,
                            attempt: answer.latest_attempt,
                        },
                        stored.claim_check.as_option().cloned().unwrap_or_default(),
                    )
                    .await?;
                self.after_settle(key, outcome).await?;
            }
            StatusKind::Failed(failed) if answer.latest_attempt > floor => {
                let outcome = self
                    .store
                    .mark_attachment_unavailable(
                        AttachmentSettle {
                            board: &key.board,
                            thread: &thread,
                            message: &message.id,
                            attachment: &key.attachment,
                            file_import_id: &key.file_import_id,
                            attempt: answer.latest_attempt,
                        },
                        failed.reason.as_known().unwrap_or_default(),
                        failed.retryable,
                    )
                    .await?;
                self.after_failure(key, answer.latest_attempt, outcome).await?;
            }
            StatusKind::Pending(_) | StatusKind::Failed(_) => return Ok(SettleProgress::Pending),
        }
        Ok(SettleProgress::Settled)
    }

    async fn after_settle(&self, key: &IndexKey, outcome: AttachmentSettleOutcome) -> Result<()> {
        match outcome {
            AttachmentSettleOutcome::Applied
            | AttachmentSettleOutcome::AlreadyHeld
            | AttachmentSettleOutcome::IgnoredGone => {
                self.index.delete_current(key).await?;
            }
            AttachmentSettleOutcome::IgnoredStale => {}
        }
        Ok(())
    }

    async fn after_failure(&self, key: &IndexKey, attempt: u32, outcome: AttachmentSettleOutcome) -> Result<()> {
        match outcome {
            AttachmentSettleOutcome::Applied | AttachmentSettleOutcome::AlreadyHeld => {
                self.index.write_floor(key, attempt).await?;
            }
            AttachmentSettleOutcome::IgnoredGone => {
                self.index.delete_current(key).await?;
            }
            AttachmentSettleOutcome::IgnoredStale => {}
        }
        Ok(())
    }

    async fn settle_step(
        &self,
        board: &str,
        attachment: &str,
        step: &str,
        outcome: StepOutcome,
        attempt: Option<&str>,
    ) -> Result<()> {
        match self
            .reactor
            .settle(board, attachment, None, step, outcome, attempt)
            .await?
        {
            Ok(()) | Err(ReactorDecideError::Settled(_) | ReactorDecideError::InFlight(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn query(
        &self,
        board: &str,
        attachment: &str,
        file_import_id: &str,
    ) -> Result<Option<GetFileImportResponse>> {
        let file_import_id = FileImportId::parse(file_import_id)
            .map_err(|error| InvalidFilesRequestError(anyhow::Error::new(error).context("invalid file import id")))?;
        let requester = requester(board, attachment).map_err(InvalidFilesRequestError)?;
        let request = GetFileImportRequest {
            file_import_id: MessageField::some(file_import_id.to_proto()),
            requester_ref: MessageField::some(requester.to_proto()),
        };
        self.files.get_file_import(request).await
    }

    fn file_import_id(&self, attachment: &Attachment) -> Result<FileImportId> {
        let source = provider_source(attachment)?;
        let provider_ref =
            ProviderFileRef::try_from(source.r#ref.as_option().context("provider attachment has no ref")?)?;
        Ok(FileImportId::derive(&self.tenant, &provider_ref))
    }

    async fn attachment(
        &self,
        board: &str,
        thread: &str,
        message: &str,
        attachment: &str,
    ) -> Result<Option<Attachment>> {
        let store = self.store.for_board(board).await?;
        let state = store.thread_state(board, thread).await?;
        Ok(state
            .message(message)
            .filter(|message| !message.is_deleted())
            .and_then(|message| message.content.as_option())
            .and_then(|content| content.attachments.iter().find(|saved| saved.id == attachment))
            .cloned())
    }

    async fn locate(&self, key: &IndexKey) -> Result<Option<(String, board_domain::thread::Message, Attachment)>> {
        let store = self.store.for_board(&key.board).await?;
        let candidates =
            crate::lookup_index::attachments::thread_candidates(store, &key.board, &key.attachment).await?;
        for thread in candidates {
            let state = store.thread_state(&key.board, &thread).await?;
            let Some(message) = state.message(&key.message).filter(|message| !message.is_deleted()) else {
                continue;
            };
            if let Some(attachment) = message
                .content
                .as_option()
                .and_then(|content| content.attachments.iter().find(|saved| saved.id == key.attachment))
            {
                return Ok(Some((thread, message.clone(), attachment.clone())));
            }
        }
        Ok(None)
    }

    async fn drain_board_events(&self, wait: Duration) -> Result<()> {
        let stream = self.store.tenant_store().stream();
        let consumer = stream
            .get_or_create_consumer(
                BOARD_TRIGGER_CONSUMER,
                pull::Config {
                    durable_name: Some(BOARD_TRIGGER_CONSUMER.to_owned()),
                    filter_subject: "trogonai.board.v1.events.*.thread.*".to_owned(),
                    ack_policy: AckPolicy::Explicit,
                    deliver_policy: DeliverPolicy::All,
                    ..Default::default()
                },
            )
            .await?;
        let mut batch = consumer
            .fetch()
            .max_messages(EVENT_BATCH)
            .expires(wait)
            .messages()
            .await?;
        while let Some(message) = batch.next().await {
            let message = message.map_err(|error| anyhow::anyhow!(error.to_string()))?;
            match self.board_event(&message).await {
                Ok(()) => message
                    .ack()
                    .await
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?,
                Err(error) => {
                    tracing::warn!(%error, "attachment import trigger will be redelivered");
                    message
                        .ack_with(AckKind::Nak(Some(std::time::Duration::from_secs(1))))
                        .await
                        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
                }
            }
        }
        Ok(())
    }

    async fn board_event(&self, message: &Message) -> Result<()> {
        let event_type = message
            .headers
            .as_ref()
            .and_then(|headers| headers.get(trogon_decider_nats::TROGON_EVENT_TYPE))
            .context("Board trigger has no stored event type")?
            .as_str();
        let Some(event) = ThreadEvent::decode(EventData::new(event_type, &message.payload))?.into_decoded() else {
            return Ok(());
        };
        let Some(board) = message.subject.as_str().split('.').nth(4) else {
            return Ok(());
        };
        let change = event.change.as_option().and_then(|change| change.change.as_ref());
        let Some(saved) = event.message.as_option() else {
            return Ok(());
        };
        if matches!(change, Some(ThreadChangeCase::Deleted(_))) {
            if saved.id == event.thread_id {
                self.gc_thread(board, &event.thread_id).await?;
            } else {
                self.gc_message(board, &saved.id).await?;
            }
            return Ok(());
        }
        let retried_attachment = match change {
            Some(ThreadChangeCase::AttachmentRetried(retried)) => Some(retried.attachment.as_str()),
            _ => None,
        };
        for attachment in saved
            .content
            .as_option()
            .into_iter()
            .flat_map(|content| content.attachments.iter())
        {
            if retried_attachment == Some(attachment.id.as_str()) && is_provider(attachment) {
                self.retry_requested(board, &event.thread_id, &saved.id, attachment)
                    .await?;
            } else {
                self.attachment_recorded(board, &event.thread_id, &saved.id, attachment)
                    .await?;
            }
        }
        Ok(())
    }

    /// Index garbage collection for a deleted attachment.
    pub async fn gc_attachment(&self, board: &str, message: &str, attachment: &str) -> Result<()> {
        self.index
            .delete_where(|key| key.board == board && key.message == message && key.attachment == attachment)
            .await?;
        Ok(())
    }

    /// Index garbage collection for a deleted message.
    pub(crate) async fn gc_message(&self, board: &str, message: &str) -> Result<()> {
        self.index
            .delete_where(|key| key.board == board && key.message == message)
            .await?;
        Ok(())
    }

    /// Index garbage collection for a deleted thread: every message it holds.
    pub(crate) async fn gc_thread(&self, board: &str, thread: &str) -> Result<()> {
        let store = self.store.for_board(board).await?;
        let state = store.thread_state(board, thread).await?;
        for message in state.messages() {
            self.gc_message(board, &message.id).await?;
        }
        Ok(())
    }

    /// Index garbage collection for a deleted board.
    pub async fn gc_board(&self, board: &str) -> Result<()> {
        self.index.delete_where(|key| key.board == board).await?;
        Ok(())
    }
}

fn is_provider(attachment: &Attachment) -> bool {
    matches!(attachment.source.as_ref(), Some(Source::Provider(_)))
}

/// User-authored messages may carry direct uploads only. Provider sources
/// come from the verified gateway translator path (ADR#0108, section 9).
pub(crate) fn action_has_provider_attachment(action: &ThreadAction) -> bool {
    let content = match action {
        ThreadAction::Post { content, .. }
        | ThreadAction::PostWithSync { content, .. }
        | ThreadAction::CreateTask { content, .. }
        | ThreadAction::Reply { content, .. }
        | ThreadAction::Edit { content, .. }
        | ThreadAction::EditTaskRoot { content, .. } => content,
        _ => return false,
    };
    content.attachments.iter().any(is_provider)
}

fn is_new_provider_attachment(attachment: &Attachment) -> bool {
    is_provider(attachment)
        && availability(attachment) == Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING)
        && attachment.settled_attempt == 0
        && attachment.retry_floor == 0
}

fn availability(attachment: &Attachment) -> Option<AttachmentAvailability> {
    attachment.availability.as_ref().and_then(|value| value.as_known())
}

fn provider_source(attachment: &Attachment) -> Result<&trogonai_board_threads_proto::threads::v1::ProviderSource> {
    match attachment.source.as_ref() {
        Some(Source::Provider(source)) => Ok(source),
        _ => Err(ThreadError::AttachmentGone.into()),
    }
}

fn requester(board: &str, attachment: &str) -> Result<RequesterRef> {
    Ok(RequesterRef::new(format!("{board}.{attachment}"))?)
}

fn import_command_id(board: &str, message: &str, attachment: &str, step: &str) -> Uuid {
    let name = format!("{board}\u{0}{message}\u{0}{attachment}\u{0}{step}");
    Uuid::new_v5(&constants::COMMAND_NAMESPACE, name.as_bytes())
}

fn answer_status(answer: &GetFileImportResponse) -> Option<StatusKind> {
    answer.status.as_option().and_then(|status| status.kind.clone())
}

/// The decisive-answer table of ADR#0108 section 9: `STORED` always decides;
/// `FAILED` decides only above the entry's floor; `PENDING` never does.
fn is_decisive(answer: &GetFileImportResponse, floor: u32) -> bool {
    match answer.status.as_option().and_then(|status| status.kind.as_ref()) {
        Some(StatusKind::Stored(_)) => true,
        Some(StatusKind::Failed(_)) => answer.latest_attempt > floor,
        Some(StatusKind::Pending(_)) | None => false,
    }
}

impl crate::Store {
    /// Observes an appended Thread event for the process manager. The Board
    /// event is the trigger; the durable trigger consumer replays it after a
    /// crash, so this path is only the low-latency copy.
    pub(crate) async fn observe_attachment_imports(
        &self,
        board: &str,
        command: &ThreadCommand,
        events: &[ThreadEvent],
    ) -> Result<()> {
        if !self.is_tenant_local_board(board) {
            return Ok(());
        }
        let deleted = match &command.action {
            ThreadAction::Delete { id, .. } => Some(id.as_str()),
            _ => None,
        };
        let mut relevant = deleted.is_some();
        for event in events {
            let Some(message) = event.message.as_option() else {
                continue;
            };
            relevant |= message
                .content
                .as_option()
                .is_some_and(|content| content.attachments.iter().any(is_provider));
        }
        if !relevant {
            return Ok(());
        }
        let Some(imports) = Box::pin(AttachmentImports::open(self, &SystemEnv)).await? else {
            return Ok(());
        };
        if let Some(id) = deleted {
            if id == command.thread_id {
                imports.gc_thread(board, &command.thread_id).await?;
            } else {
                imports.gc_message(board, id).await?;
            }
        }
        for event in events {
            let Some(message) = event.message.as_option() else {
                continue;
            };
            let retried_attachment = match event.change.as_option().and_then(|change| change.change.as_ref()) {
                Some(ThreadChangeCase::AttachmentRetried(retried)) => Some(retried.attachment.as_str()),
                _ => None,
            };
            for attachment in message
                .content
                .as_option()
                .into_iter()
                .flat_map(|content| content.attachments.iter())
            {
                if retried_attachment == Some(attachment.id.as_str()) && is_provider(attachment) {
                    imports
                        .retry_requested(board, &event.thread_id, &message.id, attachment)
                        .await?;
                } else {
                    imports
                        .attachment_recorded(board, &event.thread_id, &message.id, attachment)
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Settles a provider attachment AVAILABLE from Files' stored outcome.
    pub(crate) async fn link_attachment_file(
        &self,
        request: AttachmentSettle<'_>,
        claim_check: ClaimCheck,
    ) -> Result<AttachmentSettleOutcome> {
        if self.board_state(request.board).await?.name().is_none() {
            return Ok(AttachmentSettleOutcome::IgnoredGone);
        }
        let command = ThreadCommand {
            can_write_locked: true,
            actor_is_workload: true,
            actor_profile: None,
            thread_id: request.thread.to_owned(),
            actor: ACTOR.to_owned(),
            idempotency_key: None,
            action: ThreadAction::LinkAttachmentFile {
                message: request.message.to_owned(),
                attachment: request.attachment.to_owned(),
                file_import_id: request.file_import_id.to_owned(),
                attempt: request.attempt,
                claim_check: board_domain::thread::AttachmentClaimCheck(claim_check),
            },
        };
        match self.append_thread(request.board, &command, None).await {
            Ok(_) => Ok(AttachmentSettleOutcome::Applied),
            Err(error) => settle_error(&error),
        }
    }

    /// Settles a provider attachment UNAVAILABLE from Files' failed outcome.
    pub(crate) async fn mark_attachment_unavailable(
        &self,
        request: AttachmentSettle<'_>,
        reason: trogonai_identity_proto::trogonai::files::types::v1alpha1::FetchFailureReason,
        retryable: bool,
    ) -> Result<AttachmentSettleOutcome> {
        if self.board_state(request.board).await?.name().is_none() {
            return Ok(AttachmentSettleOutcome::IgnoredGone);
        }
        let command = ThreadCommand {
            can_write_locked: true,
            actor_is_workload: true,
            actor_profile: None,
            thread_id: request.thread.to_owned(),
            actor: ACTOR.to_owned(),
            idempotency_key: None,
            action: ThreadAction::MarkAttachmentUnavailable {
                message: request.message.to_owned(),
                attachment: request.attachment.to_owned(),
                file_import_id: request.file_import_id.to_owned(),
                attempt: request.attempt,
                reason,
                retryable,
            },
        };
        match self.append_thread(request.board, &command, None).await {
            Ok(_) => Ok(AttachmentSettleOutcome::Applied),
            Err(error) => settle_error(&error),
        }
    }

    /// A user returns an unavailable provider attachment to pending. The
    /// accepted floor is the attempt it last settled from.
    pub async fn retry_attachment(
        &self,
        board: &str,
        caller: &crate::access::Caller,
        thread: &str,
        message: &str,
        attachment: &str,
    ) -> Result<RetryAttachmentOutcome> {
        anyhow::ensure!(
            crate::attachments::valid_attachment_id(attachment),
            crate::InvalidRequest("invalid attachment ID")
        );
        let receipt = self
            .write_message(
                board,
                caller,
                thread,
                None,
                ThreadAction::RetryAttachment {
                    message: message.to_owned(),
                    attachment: attachment.to_owned(),
                },
            )
            .await?;
        let through = receipt.cursor.position(board)?;
        let state = self
            .read_thread_history_through(board, caller, thread, through)
            .await?
            .state;
        let saved = state
            .message(message)
            .and_then(|message| message.content.as_option())
            .and_then(|content| content.attachments.iter().find(|saved| saved.id == attachment))
            .context("retried attachment is missing")?;
        Ok(RetryAttachmentOutcome {
            floor: saved.retry_floor,
            revision: receipt.revision,
        })
    }
}

fn settle_error(error: &anyhow::Error) -> Result<AttachmentSettleOutcome> {
    for cause in error.chain() {
        if let Some(error) = cause.downcast_ref::<ThreadError>() {
            return match error {
                ThreadError::AttachmentGone | ThreadError::NoThread | ThreadError::NoMessage | ThreadError::Deleted => {
                    Ok(AttachmentSettleOutcome::IgnoredGone)
                }
                ThreadError::AttachmentStale => Ok(AttachmentSettleOutcome::IgnoredStale),
                ThreadError::AttachmentAlreadyHeld => Ok(AttachmentSettleOutcome::AlreadyHeld),
                _ => Err(anyhow::anyhow!(error.to_string())),
            };
        }
    }
    Err(anyhow::anyhow!(error.to_string()))
}
