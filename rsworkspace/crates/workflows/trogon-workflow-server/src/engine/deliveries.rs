use super::{Engine, controls};
use crate::catalog::{self, Trigger, Work, digest};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use trogon_workflows::{
    activation::{ContextRejected, Event},
    journal::InteractionKind,
    recipe::Recipe,
    stream::DeliveryBusy,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signal {
    run_id: String,
    occurrence: String,
    revision: String,
    outcome: String,
    payload: Value,
}

#[derive(Deserialize, serde::Serialize)]
struct Activity {
    outcome: String,
    payload: Value,
}

fn invalid(reason: &'static str) -> anyhow::Error {
    anyhow::Error::msg(ContextRejected(reason))
}

impl crate::schedule::ScheduleSink for Engine {
    fn accept_occurrence(&self, event: Event, workflow: &str) -> Result<()> {
        self.accept(event, Some(workflow))
    }
}

impl Engine {
    pub fn deliver(&self, event: Event) -> Result<()> {
        ensure!(
            !crate::schedule::is_occurrence(&event),
            invalid("reserved scheduler source")
        );
        self.accept(event, None)
    }

    fn accept(&self, event: Event, workflow: Option<&str>) -> Result<()> {
        let mut conn = self.catalog.lock()?;
        let db = conn.transaction()?;
        let fingerprint = digest(&event)?;
        let saved: Option<String> = db
            .query_row(
                "SELECT fingerprint FROM deliveries WHERE source=?1 AND delivery=?2",
                params![event.source, event.id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(saved) = saved {
            ensure!(saved == fingerprint, invalid("conflicting event"));
            return Ok(());
        }
        db.execute(
            "INSERT INTO deliveries VALUES (?1,?2,?3)",
            params![event.source, event.id, fingerprint],
        )?;
        let producer = format!("event:{}", event.source);
        if let Some(handler) = event.source.strip_prefix("watch.") {
            ensure!(
                event.approval.is_none(),
                invalid("watch signals cannot bypass approval")
            );
            let signal: Signal = serde_json::from_value(event.payload).map_err(|_| invalid("malformed signal"))?;
            ensure!(
                matches!(signal.outcome.as_str(), "new-activity" | "terminal-state")
                    && serde_json::to_vec(&signal.payload)?.len() <= 1_048_576,
                invalid("invalid watch activity")
            );
            let (status, decision): (String, String) = db
                .query_row(
                    "SELECT status,decision FROM jobs WHERE id=?1",
                    [&signal.run_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| invalid("unknown run"))?;
            let state = self.journal.inspect(&signal.run_id).map_err(|error| {
                if matches!(
                    error.downcast_ref::<rusqlite::Error>(),
                    Some(rusqlite::Error::QueryReturnedNoRows)
                ) {
                    invalid("run has no pending watches")
                } else {
                    error
                }
            })?;
            let item = state
                .pending
                .iter()
                .find(|i| i.occurrence == signal.occurrence && i.revision == signal.revision)
                .ok_or_else(|| invalid("stale signal"))?;
            ensure!(
                matches!(&item.kind,InteractionKind::Watch{handler:expected,..} if expected==handler),
                invalid("wrong handler")
            );
            ensure!(
                matches!(status.as_str(), "waiting" | "approval"),
                anyhow::Error::msg(DeliveryBusy)
            );
            let event = Event {
                source: handler.into(),
                id: event.id,
                payload: serde_json::to_value(Activity {
                    outcome: signal.outcome,
                    payload: signal.payload,
                })?,
                approval: None,
            };
            controls::queue(
                &db,
                &signal.run_id,
                &Work::Signal {
                    occurrence: signal.occurrence,
                    revision: signal.revision,
                    event,
                },
            )?;
            catalog::audit(&db, &producer, "signal", &signal.run_id, &decision)?;
        } else {
            let mut query =
                db.prepare("SELECT version,plan FROM definitions WHERE enabled=1 AND (?1 IS NULL OR name=?1)")?;
            let mut rows = query.query([workflow])?;
            while let Some(row) = rows.next()? {
                let version: String = row.get(0)?;
                let raw: String = row.get(1)?;
                let plan: Recipe = serde_json::from_str(&raw)?;
                let Some(on) = &plan.on else { continue };
                if !on.matches(&event)? {
                    continue;
                }
                let id = digest((&plan.name, &event.source, &event.id))?;
                self.catalog.enqueue(
                    &db,
                    &id,
                    &version,
                    &raw,
                    &serde_json::to_string(&Trigger::Delivery(event.clone()))?,
                )?;
                catalog::audit(&db, &producer, "start", &id, &version)?;
            }
        }
        db.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
