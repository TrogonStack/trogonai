use super::{Engine, controls};
use crate::catalog::{self, Trigger, Work, digest};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use trogon_workflows::{activation::Event, journal::InteractionKind, recipe::Recipe};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signal {
    run_id: String,
    occurrence: String,
    revision: String,
    #[serde(flatten)]
    activity: Activity,
}

#[derive(Deserialize, serde::Serialize)]
struct Activity {
    outcome: String,
    payload: Value,
}

impl Engine {
    pub fn deliver(&self, event: Event) -> Result<()> {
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
            ensure!(saved == fingerprint, "conflicting event");
            return Ok(());
        }
        db.execute(
            "INSERT INTO deliveries VALUES (?1,?2,?3)",
            params![event.source, event.id, fingerprint],
        )?;
        let producer = format!("event:{}", event.source);
        if let Some(handler) = event.source.strip_prefix("watch.") {
            ensure!(event.approval.is_none(), "watch signals cannot bypass approval");
            let signal: Signal = serde_json::from_value(event.payload)?;
            ensure!(
                matches!(signal.activity.outcome.as_str(), "new-activity" | "terminal-state"),
                "invalid watch outcome"
            );
            let run = catalog::get(&db, &signal.run_id)?;
            ensure!(run.status == "waiting", "run is not waiting");
            let state = self.journal.inspect(&run.id)?;
            let item = state
                .pending
                .iter()
                .find(|i| i.occurrence == signal.occurrence && i.revision == signal.revision)
                .context("stale signal")?;
            ensure!(
                matches!(&item.kind,InteractionKind::Watch{handler:expected,..} if expected==handler),
                "wrong handler"
            );
            let event = Event {
                source: handler.into(),
                id: event.id,
                payload: serde_json::to_value(signal.activity)?,
                approval: None,
            };
            controls::queue(
                &db,
                &run.id,
                &Work::Signal {
                    occurrence: signal.occurrence,
                    revision: signal.revision,
                    event,
                },
            )?;
            catalog::audit(&db, &producer, "signal", &run.id, &run.decision_revision)?;
        } else {
            let mut query = db.prepare("SELECT version,plan FROM definitions WHERE enabled=1")?;
            let mut rows = query.query([])?;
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
