use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::activation::{Event, Match};
use crate::recipe::Recipe;
use crate::runtime::{self, Request, Runner};

pub enum QueueDecision {
    Dispatch,
    Pending { id: String, sha: String },
    Completed,
}

pub struct Journal(Mutex<Connection>);

#[derive(Serialize)]
pub struct Outcome {
    pub run_id: String,
    pub output: String,
}

#[derive(Serialize)]
pub struct Approval {
    pub run_id: String,
    pub repository: String,
    pub number: i64,
    pub head: String,
}

pub enum Start<'a> {
    Manual {
        id: &'a str,
        inputs: Value,
    },
    Delivery {
        event: &'a Event,
        approved_head: Option<&'a str>,
    },
}

fn digest(value: impl Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&value)?)))
}

impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "use an absolute journal path");
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(path)?;
        }
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS pending(
                id TEXT PRIMARY KEY, revision TEXT NOT NULL, event TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS runs(
                id TEXT PRIMARY KEY, workflow TEXT NOT NULL, source TEXT NOT NULL,
                delivery TEXT NOT NULL, fingerprint TEXT NOT NULL, output TEXT);
             CREATE TABLE IF NOT EXISTS steps(
                run TEXT REFERENCES runs(id), occurrence TEXT NOT NULL,
                request TEXT NOT NULL, output TEXT, PRIMARY KEY(run, occurrence));",
        )?;
        Ok(Self(Mutex::new(db)))
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.0.lock().map_err(|_| anyhow::anyhow!("journal lock poisoned"))
    }

    pub fn queue_if_needed(&self, recipe: &Recipe, event: &Event, host_revision: &str) -> Result<QueueDecision> {
        let on = recipe.on.as_ref().context("workflow has no event binding")?;
        let Match::RequireApproval(sha) = on.classify(event)? else {
            return Ok(QueueDecision::Dispatch);
        };
        ensure!(
            event.payload["number"].as_i64().is_some_and(|n| n > 0),
            "missing pull request number for approval"
        );
        let id = digest((&recipe.name, &event.source, &event.id))?;
        let revision = digest((recipe, host_revision, event))?;
        let db = self.lock()?;
        db.execute(
            "INSERT INTO pending VALUES (?1,?2,?3) ON CONFLICT(id) DO NOTHING",
            params![id, revision, serde_json::to_string(event)?],
        )?;
        let (same, finished): (bool, bool) = db.query_row(
            "SELECT pending.revision=?2, runs.output IS NOT NULL FROM pending
             LEFT JOIN runs ON runs.id=pending.id WHERE pending.id=?1",
            params![id, revision],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(same, "conflicting pending delivery");
        Ok(if finished {
            QueueDecision::Completed
        } else {
            QueueDecision::Pending {
                id,
                sha: sha.to_owned(),
            }
        })
    }

    pub fn approvals(&self) -> Result<Vec<Approval>> {
        let db = self.lock()?;
        let mut query = db.prepare(
            "SELECT pending.id, json_extract(event,'$.payload.repository.full_name'),
              json_extract(event,'$.payload.number'), json_extract(event,'$.payload.pull_request.head.sha')
             FROM pending LEFT JOIN runs ON runs.id=pending.id
             WHERE runs.output IS NULL ORDER BY pending.rowid",
        )?;
        let rows = query.query_map([], |r| {
            Ok(Approval {
                run_id: r.get(0)?,
                repository: r.get(1)?,
                number: r.get(2)?,
                head: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn pending(&self, id: &str, recipe: &Recipe, host_revision: &str) -> Result<Event> {
        let (revision, bytes): (String, String) =
            self.lock()?
                .query_row("SELECT revision,event FROM pending WHERE id=?1", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
        let event = serde_json::from_str(&bytes)?;
        ensure!(
            revision == digest((recipe, host_revision, &event))?,
            "approval configuration changed"
        );
        Ok(event)
    }

    pub fn start(
        &self,
        recipe: &Recipe,
        start: Start<'_>,
        host_revision: &str,
        runner: &dyn Runner,
    ) -> Result<Option<Outcome>> {
        self.start_with_diff(recipe, start, host_revision, runner, |_| {
            anyhow::bail!("missing diff provider")
        })
    }

    pub fn start_with_diff(
        &self,
        recipe: &Recipe,
        start: Start<'_>,
        host_revision: &str,
        runner: &dyn Runner,
        diff: impl FnOnce(&Event) -> Result<String>,
    ) -> Result<Option<Outcome>> {
        let (source, delivery, inputs, evidence) = match start {
            Start::Manual { id, inputs } => ("manual", id, inputs, None),
            Start::Delivery { event, approved_head } => {
                let on = recipe.on.as_ref().context("workflow has no event binding")?;
                let Some(inputs) = on.activate_with_diff(event, approved_head, || diff(event))? else {
                    return Ok(None);
                };
                (event.source.as_str(), event.id.as_str(), inputs, Some(event))
            }
        };
        ensure!(!delivery.trim().is_empty(), "missing run identifier");
        let run_id = digest((&recipe.name, source, delivery))?;
        let fingerprint = digest((recipe, host_revision, &inputs, evidence))?;
        {
            let db = self.lock()?;
            db.execute(
                "INSERT INTO runs VALUES (?1,?2,?3,?4,?5,NULL) ON CONFLICT(id) DO NOTHING",
                params![run_id, recipe.name, source, delivery, fingerprint],
            )?;
            let (saved, output): (String, Option<String>) =
                db.query_row("SELECT fingerprint,output FROM runs WHERE id=?1", [&run_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
            ensure!(
                saved == fingerprint,
                "run identity already bound to different configuration or input"
            );
            if let Some(output) = output {
                return Ok(Some(Outcome { run_id, output }));
            }
        }
        let steps = Steps {
            journal: self,
            run_id: &run_id,
            runner,
        };
        let output = runtime::execute(recipe, &inputs, &steps).with_context(|| format!("run {run_id} incomplete"))?;
        self.lock()?.execute(
            "UPDATE runs SET output=?1 WHERE id=?2 AND output IS NULL",
            params![output, run_id],
        )?;
        Ok(Some(Outcome { run_id, output }))
    }

    pub fn output(&self, run_id: &str) -> Result<Option<String>> {
        Ok(self
            .lock()?
            .query_row("SELECT output FROM runs WHERE id=?1", [run_id], |r| r.get(0))?)
    }

    pub fn reconcile(&self, run_id: &str, occurrence: &str, output: &str) -> Result<()> {
        let changed = self.lock()?.execute(
            "UPDATE steps SET output=?1 WHERE run=?2 AND occurrence=?3 AND output IS NULL",
            params![output, run_id, occurrence],
        )?;
        ensure!(changed == 1, "no unresolved occurrence");
        Ok(())
    }
}

struct Steps<'a> {
    journal: &'a Journal,
    run_id: &'a str,
    runner: &'a dyn Runner,
}

impl Runner for Steps<'_> {
    fn run(&self, request: &Request) -> Result<String> {
        let fingerprint = digest(request)?;
        {
            let db = self.journal.lock()?;
            let claimed = db.execute(
                "INSERT INTO steps VALUES (?1,?2,?3,NULL) ON CONFLICT(run,occurrence) DO NOTHING",
                params![self.run_id, request.key, fingerprint],
            )?;
            if claimed == 0 {
                let saved: Option<Option<String>> = db
                    .query_row(
                        "SELECT output FROM steps WHERE run=?1 AND occurrence=?2 AND request=?3",
                        params![self.run_id, request.key, fingerprint],
                        |r| r.get(0),
                    )
                    .optional()?;
                return saved
                    .context("step request changed")?
                    .with_context(|| format!("{} is running or requires reconciliation", request.key));
            }
        }
        // Never repeat a call whose external outcome is unknown after a crash.
        let output = self
            .runner
            .run(request)
            .with_context(|| format!("{} requires reconciliation", request.key))?;
        self.journal.reconcile(self.run_id, &request.key, &output)?;
        Ok(output)
    }
}
