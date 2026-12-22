use super::constants::{DUE, EXPIRED, SCHEDULE, SEQUENCE};
use anyhow::{Result, ensure};
use async_nats::{HeaderMap, jetstream::Message};
use chrono::{DateTime, SecondsFormat, Utc};

use crate::{
    valid_token,
    wire::{RecordOccurrence, ReportCommand, ReportQuarantine, report_command::Action},
};

use super::{Provider, ReportReceipt, ReportStore, digest, occurrence_key, present, store::IdentityConflictError};

/// Verified Scheduler history supplied by the trusted application adapter, independently of the delivery.
pub struct RecordedSlot {
    pub schedule_id: String,
    pub sequence: u64,
    pub due_at: String,
    pub expired: bool,
    pub source_event: String,
    pub fixed_input_digest: String,
    pub destination: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Delivery {
    Recorded(ReportReceipt),
    Quarantined,
}

fn policy(app: &str, destination: &str) -> Option<&'static str> {
    if destination == format!("trogonai.report.v1.delivery.{app}") {
        return Some("fixture_fixed_v1");
    }
    [Provider::Kubernetes, Provider::WasmCloud]
        .into_iter()
        .find(|provider| destination == provider.destination(app))
        .map(Provider::live_policy)
}

pub(super) fn validate_record(app: &str, input: &RecordOccurrence) -> Result<()> {
    let due = DateTime::parse_from_rfc3339(&input.due_at)?.with_timezone(&Utc);
    ensure!(
        input.due_at == due.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        "invalid occurrence time"
    );
    ensure!(
        policy(app, &input.destination) == Some(input.policy_ref.as_str())
            && present(&input.source_event)
            && input.input_digest == digest(&input.fixed_input)
            && (1..=4096).contains(&input.fixed_input.len()),
        "wrong report source or input"
    );
    Ok(())
}

fn field(headers: &HeaderMap, name: &str) -> String {
    let mut values = headers.get_all(name);
    let Some(first) = values.next() else {
        return String::new();
    };
    if values.next().is_some() {
        return "multiple values".into();
    }
    first.as_str().into()
}

impl ReportStore {
    pub async fn consume(&self, message: &Message, slot: &RecordedSlot, now: u64) -> Result<Delivery> {
        let headers = HeaderMap::new();
        let outcome = self
            .ingest(
                message.subject.as_str(),
                message.headers.as_ref().unwrap_or(&headers),
                &message.payload,
                slot,
                now,
            )
            .await?;
        message
            .double_ack()
            .await
            .map_err(|_| anyhow::anyhow!("report delivery acknowledgement unknown"))?;
        Ok(outcome)
    }

    pub(super) async fn ingest(
        &self,
        subject: &str,
        headers: &HeaderMap,
        input: &[u8],
        slot: &RecordedSlot,
        now: u64,
    ) -> Result<Delivery> {
        let application = &self.application;
        ensure!(
            valid_token(&slot.schedule_id)
                && slot.sequence > 0
                && present(&slot.source_event)
                && !slot.fixed_input_digest.is_empty()
                && policy(application, &slot.destination).is_some(),
            "defer delivery until a verified fixed-input slot is available"
        );
        let mut raw = ReportQuarantine {
            application: application.clone(),
            destination: subject.into(),
            schedule_id: field(headers, SCHEDULE),
            occurrence_sequence: field(headers, SEQUENCE),
            due_at: field(headers, DUE),
            expired: field(headers, EXPIRED),
            input: input.to_vec(),
            observed_digest: digest(input),
            source_event: slot.source_event.clone(),
            reason: "invalid_or_changed_delivery".into(),
        };
        let record = RecordOccurrence {
            due_at: raw.due_at.clone(),
            expired: raw.expired == "true",
            destination: raw.destination.clone(),
            source_event: raw.source_event.clone(),
            input_digest: raw.observed_digest.clone(),
            policy_ref: policy(application, &slot.destination).unwrap_or_default().into(),
            fixed_input: raw.input.clone(),
        };
        if subject != slot.destination
            || raw.schedule_id != slot.schedule_id
            || raw.occurrence_sequence != slot.sequence.to_string()
            || record.due_at != slot.due_at
            || record.expired != slot.expired
            || (headers.get(EXPIRED).is_some() && raw.expired != "true")
            || raw.observed_digest != slot.fixed_input_digest
            || validate_record(application, &record).is_err()
        {
            self.quarantine(raw).await?;
            return Ok(Delivery::Quarantined);
        }
        let command = ReportCommand {
            command_id: format!("slot_{}", occurrence_key(application, &slot.schedule_id, slot.sequence)),
            schedule_id: slot.schedule_id.clone(),
            occurrence_sequence: slot.sequence,
            expected_version: 0,
            action: Some(Action::RecordOccurrence(record)),
        };
        match self.commit("subscriber", now, &command).await {
            Ok(receipt) => {
                ensure!(receipt.refusal.is_none(), "unexpected occurrence refusal");
                Ok(Delivery::Recorded(receipt))
            }
            Err(error) if error.is::<IdentityConflictError>() => {
                raw.reason = "conflicting_occurrence".into();
                self.quarantine(raw).await?;
                Ok(Delivery::Quarantined)
            }
            Err(error) => Err(error),
        }
    }
}
