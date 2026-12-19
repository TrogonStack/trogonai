use super::constants::{STREAM, SUBJECTS};
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use async_nats::jetstream::{
    self,
    context::PublishErrorKind,
    message::PublishMessage,
    stream::{Config, DiscardPolicy, PersistenceMode, RawMessageErrorKind, StorageType, Stream},
};
use prost::Message;

use super::{ReportView, Role, digest, occurrence_key, required_role};
use crate::{
    valid_token,
    wire::{
        ReportCommand, ReportQuarantine, ReportRecord, report_command::Action, report_event::Fact,
        report_record::Outcome,
    },
};

#[derive(Debug, thiserror::Error)]
#[error("report command identity conflict")]
pub(super) struct IdentityConflictError;

#[derive(Clone)]
pub struct ReportStore {
    stream: Stream,
    js: jetstream::Context,
    pub(super) application: String,
    subject: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportReceipt {
    pub sequence: u64,
    pub version: u64,
    pub recovered: bool,
    pub refusal: Option<String>,
}

#[derive(Default)]
struct History {
    head: u64,
    digest: String,
    runs: BTreeMap<String, ReportView>,
    leases: BTreeSet<String>,
    receipts: BTreeMap<String, (String, ReportReceipt)>,
}

impl History {
    fn observe(&mut self, app: &str, sequence: u64, bytes: &[u8]) -> Result<()> {
        let record = ReportRecord::decode(bytes)?;
        ensure!(
            record.application == app
                && valid_token(&record.schedule_id)
                && record.occurrence_sequence > 0
                && sequence > self.head
                && record.previous_sequence == self.head
                && record.previous_digest == self.digest
                && valid_token(&record.command_id)
                && !self.receipts.contains_key(&record.command_id),
            "inconsistent report history"
        );
        let key = occurrence_key(app, &record.schedule_id, record.occurrence_sequence);
        let run = self.runs.entry(key).or_default();
        let refusal = match record.outcome.context("missing report outcome")? {
            Outcome::Accepted(event) => {
                let fact = event.fact.context("missing report event")?;
                if let Fact::ReportLeaseBound(lease) = &fact {
                    ensure!(self.leases.insert(lease.lease_id.clone()), "reused report lease");
                }
                run.apply(&fact);
                None
            }
            Outcome::Refused(reason) => Some(reason),
        };
        ensure!(record.version == run.version, "inconsistent occurrence version");
        self.receipts.insert(
            record.command_id,
            (
                record.command_digest,
                ReportReceipt {
                    sequence,
                    version: run.version,
                    recovered: true,
                    refusal,
                },
            ),
        );
        self.digest = digest(bytes);
        self.head = sequence;
        Ok(())
    }
}

impl ReportStore {
    pub async fn open(client: async_nats::Client, application: &str, replicas: usize) -> Result<Self> {
        Self::connect(client, application, replicas, None).await
    }

    pub async fn resume(
        client: async_nats::Client,
        application: &str,
        replicas: usize,
        incarnation: &str,
    ) -> Result<Self> {
        Self::connect(client, application, replicas, Some(incarnation)).await
    }

    async fn connect(
        client: async_nats::Client,
        app: &str,
        replicas: usize,
        incarnation: Option<&str>,
    ) -> Result<Self> {
        ensure!(valid_token(app) && matches!(replicas, 1 | 3), "invalid report scope");
        let js = jetstream::new(client);
        let stream = if incarnation.is_none() {
            js.get_or_create_stream(Config {
                name: STREAM.into(),
                subjects: SUBJECTS.map(String::from).to_vec(),
                num_replicas: replicas,
                max_messages: 1_000_000,
                max_bytes: 256 << 20,
                storage: StorageType::File,
                discard: DiscardPolicy::New,
                deny_delete: true,
                deny_purge: true,
                ..Config::default()
            })
            .await?
        } else {
            js.get_stream(STREAM).await?
        };
        let store = Self {
            js,
            stream,
            application: app.to_owned(),
            subject: format!("trogonai.report.v1.events.{app}"),
        };
        ensure!(
            store.stream.cached_info().config.num_replicas == replicas
                && incarnation.is_none_or(|id| id == store.incarnation()),
            "report storage identity changed"
        );
        store.verify().await?;
        Ok(store)
    }

    pub fn incarnation(&self) -> String {
        self.stream.cached_info().created.to_string()
    }

    async fn verify(&self) -> Result<()> {
        let info = self.stream.get_info().await?;
        let original = self.stream.cached_info();
        let cfg = &info.config;
        ensure!(
            cfg.name == STREAM
                && cfg.subjects == SUBJECTS
                && cfg.num_replicas == original.config.num_replicas
                && cfg.storage == StorageType::File
                && cfg.retention == jetstream::stream::RetentionPolicy::Limits
                && cfg.discard == DiscardPolicy::New
                && cfg.max_age.is_zero()
                && cfg.max_messages_per_subject <= 0
                && cfg.max_bytes > 0
                && cfg.persist_mode != Some(PersistenceMode::Async)
                && !cfg.no_ack
                && !cfg.allow_message_ttl
                && cfg.deny_delete
                && cfg.deny_purge
                && !cfg.allow_rollup
                && cfg.subject_transform.is_none()
                && cfg.sources.is_none()
                && cfg.mirror.is_none()
                && cfg.republish.is_none()
                && info.created == original.created
                && info.state.last_sequence == info.state.messages
                && info.state.last_sequence >= original.state.last_sequence,
            "unsafe or incomplete report ledger"
        );
        Ok(())
    }

    async fn history(&self) -> Result<History> {
        self.verify().await?;
        let mut history = History::default();
        let head = match self.stream.get_last_raw_message_by_subject(&self.subject).await {
            Ok(record) => record,
            Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => {
                self.verify().await?;
                return Ok(history);
            }
            Err(e) => return Err(e.into()),
        };
        while history.head < head.sequence {
            let message = self
                .stream
                .get_first_raw_message_by_subject(&self.subject, history.head + 1)
                .await?;
            ensure!(
                message.subject.as_str() == self.subject && message.sequence <= head.sequence,
                "wrong report subject or position"
            );
            ensure!(
                message
                    .headers
                    .get("Nats-Expected-Stream")
                    .is_some_and(|h| h.as_str() == STREAM)
                    && message
                        .headers
                        .get("Nats-Expected-Last-Subject-Sequence")
                        .is_some_and(|h| h.as_str().parse::<u64>() == Ok(history.head))
                    && message
                        .headers
                        .get("Nats-Expected-Last-Subject-Sequence-Subject")
                        .is_none(),
                "unguarded report history"
            );
            history.observe(&self.application, message.sequence, &message.payload)?;
        }
        ensure!(history.digest == digest(&head.payload), "report prefix changed");
        self.verify().await?;
        Ok(history)
    }

    pub async fn view(&self, schedule: &str, sequence: u64) -> Result<ReportView> {
        ensure!(valid_token(schedule) && sequence > 0, "invalid occurrence");
        let key = occurrence_key(&self.application, schedule, sequence);
        Ok(self.history().await?.runs.remove(&key).unwrap_or_default())
    }

    pub async fn submit(&self, role: Role, now: u64, command: &ReportCommand) -> Result<ReportReceipt> {
        self.commit(role.name(), now, command).await
    }

    pub(super) async fn commit(&self, role: &str, now: u64, command: &ReportCommand) -> Result<ReportReceipt> {
        ensure!(
            valid_token(&command.schedule_id)
                && command.occurrence_sequence > 0
                && valid_token(&command.command_id)
                && command.encoded_len() <= 64 * 1024
                && now > 0,
            "invalid report command"
        );
        let action = command.action.as_ref().context("missing report command")?;
        ensure!(
            role == required_role(action) && command.command_id.starts_with("slot_") == (role == "subscriber"),
            "unauthorized report role"
        );
        let app = &self.application;
        let key = occurrence_key(app, &command.schedule_id, command.occurrence_sequence);
        let intent = digest(&command.encode_to_vec());
        for _ in 0..8 {
            let mut history = self.history().await?;
            if let Some((saved, receipt)) = history.receipts.remove(&command.command_id) {
                ensure!(intent == saved, IdentityConflictError);
                return Ok(receipt);
            }
            let run = history.runs.remove(&key).unwrap_or_default();
            let decision = match action {
                Action::BindReportLease(lease) if history.leases.contains(&lease.lease_id) => {
                    Err(anyhow::anyhow!("reused report allocation"))
                }
                _ => run.decide(app, command, now),
            };
            let (version, outcome, refusal) = match decision {
                Ok(event) => (run.version + 1, Outcome::Accepted(Box::new(event)), None),
                Err(error) => (
                    run.version,
                    Outcome::Refused(error.to_string()),
                    Some(error.to_string()),
                ),
            };
            let record = ReportRecord {
                application: app.clone(),
                schedule_id: command.schedule_id.clone(),
                occurrence_sequence: command.occurrence_sequence,
                command_id: command.command_id.clone(),
                command_digest: intent.clone(),
                previous_sequence: history.head,
                previous_digest: history.digest,
                version,
                decided_at: now,
                role: role.into(),
                outcome: Some(outcome),
            };
            let bytes = record.encode_to_vec();
            let proposal = PublishMessage::build()
                .expected_stream(STREAM)
                .expected_last_subject_sequence(history.head)
                .payload(bytes.clone().into());
            let ack = match self.js.send_publish(self.subject.clone(), proposal).await?.await {
                Ok(ack) if ack.stream == STREAM && !ack.duplicate && ack.sequence > history.head => ack,
                Err(e) if e.kind() == PublishErrorKind::WrongLastSequence => continue,
                _ => bail!("unknown report outcome, recover by original command ID"),
            };
            let stored = self.stream.get_raw_message(ack.sequence).await?;
            ensure!(
                stored.subject.as_str() == self.subject && stored.payload.as_ref() == bytes.as_slice(),
                "report record readback failed"
            );
            return Ok(ReportReceipt {
                sequence: ack.sequence,
                version,
                recovered: false,
                refusal,
            });
        }
        bail!("concurrent report decisions, retry original command")
    }

    pub(super) async fn quarantine(&self, record: ReportQuarantine) -> Result<()> {
        let bytes = record.encode_to_vec();
        let subject = format!("trogonai.report.v1.quarantine.{}.{}", self.application, digest(&bytes));
        let proposal = PublishMessage::build()
            .expected_stream(STREAM)
            .expected_last_subject_sequence(0)
            .payload(bytes.clone().into());
        match self.js.send_publish(subject.clone(), proposal).await?.await {
            Ok(ack) if ack.stream == STREAM && !ack.duplicate && ack.sequence > 0 => (),
            Err(e) if e.kind() == PublishErrorKind::WrongLastSequence => (),
            _ => bail!("could not confirm report quarantine"),
        }
        let stored = self.stream.get_last_raw_message_by_subject(&subject).await?;
        ensure!(
            stored.payload.as_ref() == bytes.as_slice(),
            "quarantine record mismatch"
        );
        Ok(())
    }
}
