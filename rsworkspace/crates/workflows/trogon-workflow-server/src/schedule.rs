use crate::catalog;
use anyhow::{Context, Result, ensure};
use async_nats::{HeaderMap, jetstream};
use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, num::NonZeroU64};
use trogon_nats::NatsToken;
use trogon_scheduler_domain::domain::ScheduleId;
use trogon_workflows::{
    activation::{Connector, ContextRejected, Event},
    stream,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Subscription {
    stream: String,
    consumer: String,
    subject: String,
    bindings: Vec<Binding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    schedule_id: String,
    workflow: String,
}

#[derive(Serialize)]
struct Occurrence {
    schedule_id: String,
    sequence: NonZeroU64,
    occurrence_at: String,
    data: Value,
}

pub(super) trait ScheduleSink {
    fn accept_occurrence(&self, event: Event, workflow: &str) -> Result<()>;
}

impl Subscription {
    pub(super) fn validate(&self, events: Option<&crate::Subscription>) -> Result<()> {
        ensure!(
            NatsToken::new(&self.stream).is_ok()
                && NatsToken::new(&self.consumer).is_ok()
                && self.subject.split('.').all(|part| NatsToken::new(part).is_ok())
                && !self.bindings.is_empty(),
            "configure a schedule stream, durable, exact subject and bindings"
        );
        if let Some(events) = events {
            ensure!(
                self.subject != events.subject && (self.stream != events.stream || self.consumer != events.consumer),
                "use a separate subject and consumer for schedules"
            );
        }
        let mut seen = BTreeSet::new();
        for binding in &self.bindings {
            let id = ScheduleId::parse(&binding.schedule_id).map_err(|_| anyhow::anyhow!("invalid schedule ID"))?;
            ensure!(
                id.to_string() == binding.schedule_id
                    && seen.insert(&binding.schedule_id)
                    && catalog::valid_name(&binding.workflow),
                "expected a unique canonical schedule ID and valid workflow name"
            );
        }
        Ok(())
    }

    pub(super) async fn consume(&self, js: &jetstream::Context, sink: &impl ScheduleSink, once: bool) -> Result<()> {
        stream::consume(
            js,
            stream::Subscription {
                stream: &self.stream,
                consumer: &self.consumer,
                subject: &self.subject,
                claim_bucket: None,
            },
            &Scheduler,
            |event| self.deliver(sink, event),
            once,
        )
        .await
    }

    fn deliver(&self, sink: &impl ScheduleSink, mut event: Event) -> Result<()> {
        let id = event.payload["schedule_id"].as_str().context("missing schedule ID")?;
        let sequence = event.payload["sequence"]
            .as_u64()
            .context("missing occurrence sequence")?;
        let Some(binding) = self.bindings.iter().find(|binding| binding.schedule_id == id) else {
            return Ok(());
        };
        // The listener verifies Nats-Msg-Id before we normalize retries of the same slot.
        event.id = format!("{id}:{sequence}");
        sink.accept_occurrence(event, &binding.workflow)
    }
}

pub(crate) struct Scheduler;

pub(crate) fn is_occurrence(event: &Event) -> bool {
    event.source == "scheduler.occurrence"
}

fn header<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>> {
    let mut values = headers
        .iter()
        .filter(|(key, _)| AsRef::<str>::as_ref(*key).eq_ignore_ascii_case(name))
        .flat_map(|(_, values)| values);
    let first = values.next();
    ensure!(values.next().is_none(), "duplicate schedule header");
    Ok(first.map(|value| value.as_str()))
}

impl Connector for Scheduler {
    fn identity(&self) -> Value {
        Value::from("scheduler.occurrence")
    }

    fn supports_claim_checks(&self) -> bool {
        false
    }

    fn decode(&self, id: &str, headers: &HeaderMap, body: &[u8]) -> Result<Option<Event>> {
        ensure!(
            header(headers, trogon_nats::jetstream::HEADER_CLAIM_CHECK)?.is_none(),
            "expected an inline schedule payload"
        );
        ensure!(header(headers, "Nats-Msg-Id")? == Some(id), "unexpected message ID");
        let schedule =
            ScheduleId::from_recorded(header(headers, "Trogon-Schedule-Id")?.context("missing schedule ID")?)?;
        let sequence: NonZeroU64 = header(headers, "Trogon-Schedule-Occurrence-Sequence")?
            .context("missing occurrence sequence")?
            .parse()?;
        let at = DateTime::parse_from_rfc3339(
            header(headers, "Trogon-Schedule-Occurrence-At")?.context("missing occurrence time")?,
        )?;
        ensure!(at.offset().local_minus_utc() == 0, "expected UTC occurrence");
        match header(headers, "Trogon-Schedule-Occurrence-Expired")? {
            Some("true") => return Ok(None),
            Some(_) => anyhow::bail!("invalid expiry"),
            None => {}
        }
        ensure!(
            header(headers, "Content-Type")? == Some("application/json") && body.len() <= 1_048_576,
            "expected a JSON schedule payload up to 1 MiB"
        );
        let data: Value = serde_json::from_slice(body)?;
        ensure!(data.is_object(), "expected a schedule payload object");
        Ok(Some(Event {
            source: "scheduler.occurrence".into(),
            id: id.into(),
            approval: None,
            payload: serde_json::to_value(Occurrence {
                schedule_id: schedule.to_string(),
                sequence,
                occurrence_at: at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
                data,
            })?,
        }))
    }

    fn resolve(&self, _: &Event, _: &str) -> Result<Value> {
        Err(anyhow::Error::msg(ContextRejected(
            "scheduled inputs must be in the delivery",
        )))
    }
}
