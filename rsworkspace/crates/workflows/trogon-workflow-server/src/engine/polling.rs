use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::task::JoinSet;
use trogon_workflows::{
    activation::Event,
    journal::{Interaction, InteractionKind},
};

use super::{Engine, controls};
use crate::catalog::{self, Work};

mod command;

pub type Commands = BTreeMap<String, Vec<String>>;

struct Poll {
    run: String,
    occurrence: String,
    revision: String,
    handler: String,
    config: Value,
    cursor: Option<Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    Idle,
    NewActivity,
    TerminalState,
}

#[derive(Deserialize)]
struct Observation {
    outcome: Outcome,
    cursor: Value,
    #[serde(skip)]
    new_keys: Vec<String>,
    #[serde(default)]
    payload: Value,
}

#[derive(Serialize)]
struct Activity {
    outcome: Outcome,
    payload: Value,
}

fn node(key: &str) -> Result<&str> {
    key.rsplit('/').next().context("missing watch identifier")
}

fn seen(db: &Connection, run: &str, watch: &str, key: &str) -> Result<bool> {
    let mut query = db.prepare_cached("SELECT 1 FROM github_watch_history WHERE run=?1 AND watch=?2 AND key=?3")?;
    Ok(query.exists(params![run, watch, key])?)
}

impl Engine {
    pub fn with_commands(mut self, commands: Commands) -> Result<Self> {
        for (key, argv) in &commands {
            ensure!(
                !key.trim().is_empty()
                    && argv
                        .first()
                        .is_some_and(|bin| Path::new(bin).is_absolute() && Path::new(bin).is_file()),
                "watch commands require absolute executable paths"
            );
        }
        self.catalog.profile = catalog::digest((&self.catalog.profile, &commands))?;
        self.commands = commands;
        Ok(self)
    }

    pub(super) fn schedule(&self, db: &Connection, id: &str, pending: &[Interaction]) -> Result<()> {
        let mut scheduled = Vec::new();
        for item in pending {
            let InteractionKind::Watch { handler, config, .. } = &item.kind else {
                continue;
            };
            let enabled = match handler.as_str() {
                "github-pr" => self.reviews.is_some(),
                "command" => config["command"]
                    .as_str()
                    .is_some_and(|name| self.commands.contains_key(name)),
                _ => false,
            };
            if enabled {
                scheduled.push(&item.occurrence);
                db.execute(
                    "INSERT INTO polls VALUES(?1,?2,?3,?4,?5,unixepoch())
                     ON CONFLICT(run,occurrence) DO UPDATE SET revision=excluded.revision,
                     handler=excluded.handler,config=excluded.config,due=excluded.due
                     WHERE polls.revision != excluded.revision",
                    params![
                        id,
                        item.occurrence,
                        item.revision,
                        handler,
                        serde_json::to_string(config)?
                    ],
                )?;
            }
        }
        db.execute(
            "DELETE FROM polls WHERE run=?1 AND occurrence NOT IN (SELECT value FROM json_each(?2))",
            params![id, serde_json::to_string(&scheduled)?],
        )?;
        Ok(())
    }

    fn due(&self, active: &BTreeSet<String>) -> Result<Option<Poll>> {
        let db = self.catalog.lock()?;
        let mut query = db.prepare(
            "SELECT run,occurrence,revision,handler,config FROM polls JOIN jobs ON jobs.id=polls.run
          WHERE due<=unixepoch() AND jobs.status IN ('waiting','approval') AND jobs.profile=?1
            AND run NOT IN (SELECT value FROM json_each(?2)) ORDER BY due LIMIT 1",
        )?;
        let mut rows = query.query(params![self.catalog.profile, serde_json::to_string(active)?])?;
        let Some(row) = rows.next()? else { return Ok(None) };
        let run: String = row.get(0)?;
        let occurrence: String = row.get(1)?;
        let cursor: Option<String> = db
            .query_row(
                "SELECT value FROM cursors WHERE run=?1 AND watch=?2",
                params![run, node(&occurrence)?],
                |r| r.get(0),
            )
            .optional()?;
        let config: Value = serde_json::from_str(&row.get::<_, String>(4)?)?;
        let delay = i64::try_from(
            config["pollIntervalSec"]
                .as_u64()
                .unwrap_or(60)
                .min(u64::from(u32::MAX)),
        )?;
        db.execute(
            "UPDATE polls SET due=unixepoch()+?3 WHERE run=?1 AND occurrence=?2",
            params![run, occurrence, delay],
        )?;
        Ok(Some(Poll {
            run,
            occurrence,
            revision: row.get(2)?,
            handler: row.get(3)?,
            config,
            cursor: cursor.map(|v| serde_json::from_str(&v)).transpose()?,
        }))
    }

    fn observed(&self, poll: Poll, observation: Result<Observation>) -> Result<()> {
        let observation = observation.and_then(|value| {
            ensure!(
                serde_json::to_vec(&value.cursor)?.len() <= 1_048_576,
                "watch cursor too large"
            );
            ensure!(
                serde_json::to_vec(&value.payload)?.len() <= 1_048_576,
                "watch result too large"
            );
            Ok(value)
        });
        let mut conn = self.catalog.lock()?;
        let tx = conn.transaction()?;
        let eligible: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM polls JOIN jobs ON jobs.id=polls.run
             WHERE run=?1 AND occurrence=?2 AND revision=?3 AND jobs.status IN ('waiting','approval'))",
            params![poll.run, poll.occurrence, poll.revision],
            |row| row.get(0),
        )?;
        if !eligible {
            return Ok(());
        }
        let Ok(observation) = observation else {
            tx.execute(
                "UPDATE jobs SET error='Watch unavailable. Retrying at the configured interval.' WHERE id=?1",
                [&poll.run],
            )?;
            tx.commit()?;
            return Ok(());
        };
        tx.execute("UPDATE jobs SET error='' WHERE id=?1", [&poll.run])?;
        let cursor = serde_json::to_string(&observation.cursor)?;
        tx.execute(
            "INSERT INTO cursors VALUES(?1,?2,?3) ON CONFLICT(run,watch) DO UPDATE SET value=excluded.value",
            params![poll.run, node(&poll.occurrence)?, cursor],
        )?;
        if !observation.new_keys.is_empty() {
            let watch = node(&poll.occurrence)?;
            let mut insert = tx.prepare("INSERT INTO github_watch_history VALUES(?1,?2,?3) ON CONFLICT DO NOTHING")?;
            for key in observation.new_keys {
                insert.execute(params![poll.run, watch, key])?;
            }
        }
        if !matches!(observation.outcome, Outcome::Idle) {
            let event = Event {
                source: poll.handler,
                id: catalog::revision(),
                approval: None,
                payload: serde_json::to_value(Activity {
                    outcome: observation.outcome,
                    payload: observation.payload,
                })?,
            };
            catalog::audit(&tx, "watch", "signal", &poll.run, &poll.revision)?;
            controls::queue(
                &tx,
                &poll.run,
                &Work::Signal {
                    occurrence: poll.occurrence,
                    revision: poll.revision,
                    event,
                },
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    async fn observe(&self, poll: &Poll) -> Result<Observation> {
        let workspace = self.catalog.home.join("watch");
        if poll.handler == "command" {
            let name = poll.config["command"].as_str().context("missing command")?;
            let argv = self.commands.get(name).context("unknown watch command")?;
            return command::observe(argv, &workspace, poll).await;
        }
        let client = self.reviews.as_ref().context("GitHub not configured")?.client.clone();
        let mut config = poll.config.clone();
        let cursor = poll.cursor.clone();
        let catalog = self.catalog.home.join("catalog.sqlite");
        let run = poll.run.clone();
        let watch = node(&poll.occurrence)?.to_owned();
        let result = tokio::task::spawn_blocking(move || {
            if let Some(path) = config.get("prRef").and_then(Value::as_str) {
                let dir = cap_std::fs::Dir::open_ambient_dir(workspace, cap_std::ambient_authority())?;
                let mut file = dir.open(path)?;
                ensure!(
                    file.metadata()?.is_file() && file.metadata()?.len() <= 65536,
                    "invalid PR reference"
                );
                let reference: Value = serde_json::from_reader((&mut file).take(65537))?;
                config.as_object_mut().context("invalid watch")?.remove("prRef");
                config["url"] = reference["url"].clone();
            }
            let db = Connection::open_with_flags(catalog, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            client.poll_pull_request(&config, cursor.as_ref(), |key| seen(&db, &run, &watch, key))
        })
        .await??;
        let outcome = if result.terminal {
            Outcome::TerminalState
        } else if result.activity.is_some() {
            Outcome::NewActivity
        } else {
            Outcome::Idle
        };
        Ok(Observation {
            outcome,
            cursor: result.cursor,
            new_keys: result.new_keys,
            payload: result.activity.unwrap_or_default(),
        })
    }

    #[cfg(all(test, unix))]
    pub(super) async fn poll_once(&self) -> Result<bool> {
        let Some(poll) = self.due(&BTreeSet::new())? else {
            return Ok(false);
        };
        let observation = self.observe(&poll).await;
        self.observed(poll, observation)?;
        Ok(true)
    }

    pub async fn poll_watches(self: &Arc<Self>) -> Result<()> {
        let max_concurrent = 8;
        let mut pending = JoinSet::new();
        // Each run has one durable work slot, shared by its pending watches.
        let mut active = BTreeSet::new();
        loop {
            while pending.len() < max_concurrent {
                let Some(poll) = self.due(&active)? else { break };
                active.insert(poll.run.clone());
                let engine = self.clone();
                pending.spawn(async move {
                    let observation = engine.observe(&poll).await;
                    (poll, observation)
                });
            }
            tokio::select! {
                Some(done) = pending.join_next(), if !pending.is_empty() => {
                    let (poll, observation) = done?;
                    active.remove(&poll.run);
                    self.observed(poll, observation)?;
                }
                () = tokio::time::sleep(Duration::from_secs(1)), if pending.len() < max_concurrent => {}
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
