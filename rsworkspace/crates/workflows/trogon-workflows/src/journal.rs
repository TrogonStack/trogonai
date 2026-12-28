use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::activation::{Connector, ContextRejected, Event};
use crate::recipe::Recipe;
use crate::runtime::{self, Reply, Request, Runner, Suspended};
mod controls;
pub use crate::runtime::InteractionKind;
pub use controls::{Decision, Interaction, RunState, RunStatus};

pub enum QueueDecision {
    Dispatch,
    Ignore,
    Pending { id: String, revision: String },
    Completed,
}

pub struct Journal {
    db: Mutex<Connection>,
    path: PathBuf,
}

pub enum DispatchError {
    NotStarted(anyhow::Error),
    Uncertain(anyhow::Error),
}

pub trait Dispatch: Sync {
    fn dispatch(&self, request: &Request, stdout: File) -> Result<String, DispatchError>;
}

impl<T: Runner> Dispatch for T {
    fn dispatch(&self, request: &Request, _: File) -> Result<String, DispatchError> {
        self.run(request).map_err(DispatchError::Uncertain)
    }
}

#[derive(Serialize)]
pub struct Outcome {
    pub run_id: String,
    pub output: String,
}

#[derive(Serialize)]
pub struct Approval {
    pub run_id: String,
    pub subject: String,
    pub revision: String,
}

pub enum Start<'a> {
    Manual {
        id: &'a str,
        inputs: Value,
    },
    Delivery {
        event: &'a Event,
        approved_revision: Option<&'a str>,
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
             CREATE TABLE IF NOT EXISTS run_inputs(
                run TEXT PRIMARY KEY REFERENCES runs(id), inputs TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS steps(
                run TEXT REFERENCES runs(id), occurrence TEXT NOT NULL,
                request TEXT NOT NULL, output TEXT, PRIMARY KEY(run, occurrence));
             CREATE TABLE IF NOT EXISTS attempts(
                id INTEGER PRIMARY KEY AUTOINCREMENT, run TEXT REFERENCES runs(id),
                occurrence TEXT NOT NULL, release_reason TEXT);
             CREATE UNIQUE INDEX IF NOT EXISTS active_attempt
                ON attempts(run, occurrence) WHERE release_reason IS NULL;",
        )?;
        controls::initialize(&db)?;
        Ok(Self {
            db: Mutex::new(db),
            path: path.to_owned(),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db.lock().map_err(|_| anyhow::anyhow!("journal lock poisoned"))
    }

    pub fn queue_if_needed(&self, recipe: &Recipe, event: &Event, host_revision: &str) -> Result<QueueDecision> {
        let on = recipe.on.as_ref().context("workflow has no event binding")?;
        if !on.matches(event)? {
            return Ok(QueueDecision::Ignore);
        }
        let id = digest((&recipe.name, &event.source, &event.id))?;
        let Some(approval) = &event.approval else {
            let rejected: Option<String> = self
                .lock()?
                .query_row(
                    "SELECT fingerprint FROM runs JOIN rejected ON runs.id=rejected.run WHERE runs.id=?1",
                    [&id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(saved) = rejected {
                ensure!(
                    saved == digest((recipe, host_revision, event))?,
                    "conflicting rejected delivery"
                );
                return Ok(QueueDecision::Ignore);
            }
            return Ok(QueueDecision::Dispatch);
        };
        let revision = digest((recipe, host_revision, event))?;
        let mut connection = self.lock()?;
        let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        db.execute(
            "INSERT INTO pending VALUES (?1,?2,?3) ON CONFLICT(id) DO NOTHING",
            params![id, revision, serde_json::to_string(event)?],
        )?;
        let (same, finished): (bool, bool) = db.query_row(
            "SELECT pending.revision=?2 AND (runs.id IS NULL OR runs.fingerprint=?2),
                    runs.output IS NOT NULL FROM pending
             LEFT JOIN runs ON runs.id=pending.id WHERE pending.id=?1",
            params![id, revision],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(same, "conflicting pending delivery");
        let rejected: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM rejected WHERE run=?1)", [&id], |r| {
            r.get(0)
        })?;
        db.commit()?;
        Ok(if rejected {
            QueueDecision::Ignore
        } else if finished {
            QueueDecision::Completed
        } else {
            QueueDecision::Pending {
                id,
                revision: approval.revision.clone(),
            }
        })
    }

    pub fn approvals(&self) -> Result<Vec<Approval>> {
        let db = self.lock()?;
        let mut query = db.prepare(
            "SELECT pending.id, json_extract(event,'$.approval.subject'),json_extract(event,'$.approval.revision')
             FROM pending LEFT JOIN runs ON runs.id=pending.id
             WHERE runs.id IS NULL AND NOT EXISTS(SELECT 1 FROM rejected WHERE run=pending.id) ORDER BY pending.rowid",
        )?;
        let rows = query.query_map([], |r| {
            Ok(Approval {
                run_id: r.get(0)?,
                subject: r.get(1)?,
                revision: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn pending(&self, id: &str, recipe: &Recipe, host_revision: &str) -> Result<Event> {
        let (revision, bytes): (String, String) = self.lock()?.query_row(
            "SELECT revision,event FROM pending WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM rejected WHERE run=?1)",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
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
        runner: &dyn Dispatch,
        connector: &dyn Connector,
    ) -> Result<Option<Outcome>> {
        self.handle(recipe, start, host_revision, runner, connector)?
            .map(|state| {
                Ok(Outcome {
                    output: state
                        .output
                        .with_context(|| format!("run {} incomplete ({:?})", state.run_id, state.status))?,
                    run_id: state.run_id,
                })
            })
            .transpose()
    }

    pub fn handle(
        &self,
        recipe: &Recipe,
        start: Start<'_>,
        host_revision: &str,
        runner: &dyn Dispatch,
        connector: &dyn Connector,
    ) -> Result<Option<RunState>> {
        let (source, delivery, fingerprint) = match &start {
            Start::Manual { id, inputs } => ("manual", *id, digest((recipe, host_revision, inputs))?),
            Start::Delivery {
                event,
                approved_revision,
            } => {
                let on = recipe.on.as_ref().context("workflow has no event binding")?;
                if !on.matches(event)? {
                    return Ok(None);
                }
                ensure!(
                    event.approval.as_ref().map(|approval| approval.revision.as_str()) == *approved_revision,
                    "delivery approval missing or mismatched"
                );
                (
                    event.source.as_str(),
                    event.id.as_str(),
                    digest((recipe, host_revision, event))?,
                )
            }
        };
        ensure!(!delivery.trim().is_empty(), "missing run identifier");
        let run_id = digest((&recipe.name, source, delivery))?;
        let saved_inputs: Option<String> = {
            let mut connection = self.lock()?;
            let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let rejected: bool =
                db.query_row("SELECT EXISTS(SELECT 1 FROM rejected WHERE run=?1)", [&run_id], |r| {
                    r.get(0)
                })?;
            ensure!(!rejected, "run rejected");
            let pending: Option<String> = db
                .query_row("SELECT revision FROM pending WHERE id=?1", [&run_id], |row| row.get(0))
                .optional()?;
            ensure!(
                pending.is_none_or(|rev| rev == fingerprint),
                "conflicting pending delivery"
            );
            db.execute(
                "INSERT INTO runs VALUES (?1,?2,?3,?4,?5,NULL) ON CONFLICT(id) DO NOTHING",
                params![run_id, recipe.name, source, delivery, fingerprint],
            )?;
            let (saved, output, inputs): (String, Option<String>, Option<String>) = db.query_row(
                "SELECT fingerprint,output,inputs FROM runs
                     LEFT JOIN run_inputs ON runs.id=run_inputs.run WHERE runs.id=?1",
                [&run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            ensure!(
                saved == fingerprint,
                "run identity already bound to different configuration or input"
            );
            let event = match &start {
                Start::Manual { .. } => None,
                Start::Delivery { event, .. } => Some(serde_json::to_string(event)?),
            };
            db.execute(
                "INSERT INTO controls(run,binding,event) VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",
                params![run_id, digest((recipe, host_revision))?, event],
            )?;
            db.commit()?;
            if let Some(output) = output {
                return Ok(Some(RunState {
                    run_id,
                    output: Some(output),
                    pending: Vec::new(),
                    status: RunStatus::Completed,
                }));
            }
            inputs
        };
        if saved_inputs.is_none() {
            let resolved = match start {
                Start::Manual { inputs, .. } => Ok(inputs),
                Start::Delivery { event, .. } => recipe
                    .on
                    .as_ref()
                    .context("workflow has no event binding")?
                    .inputs(event, connector),
            };
            // Resolution runs outside the lock. Only the first durable outcome may win.
            let inputs = match resolved {
                Err(error) if error.is::<ContextRejected>() => {
                    let changed = self.lock()?.execute(
                        "INSERT INTO rejected(run, occurrence, revision)
                         SELECT id, '/', fingerprint FROM runs WHERE id=?1 AND output IS NULL
                         AND NOT EXISTS(SELECT 1 FROM run_inputs WHERE run=?1)
                         ON CONFLICT(run) DO NOTHING",
                        [&run_id],
                    )?;
                    ensure!(changed == 1, "delivery already settled");
                    return Err(error);
                }
                other => other?,
            };
            self.lock()?.execute(
                "INSERT INTO run_inputs SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM rejected WHERE run=?1)
                 ON CONFLICT(run) DO NOTHING",
                params![run_id, serde_json::to_string(&inputs)?],
            )?;
        }
        self.rerun(&run_id, recipe, host_revision, runner).map(Some)
    }

    pub(crate) fn manual_run(&self, id: &str, recipe: &Recipe, host_revision: &str) -> Result<bool> {
        Ok(self.lock()?.query_row(
            "SELECT source='manual' FROM runs JOIN controls ON runs.id=controls.run WHERE run=?1 AND binding=?2",
            params![id, digest((recipe, host_revision))?],
            |r| r.get(0),
        )?)
    }

    pub fn rerun(&self, run_id: &str, recipe: &Recipe, host_revision: &str, runner: &dyn Dispatch) -> Result<RunState> {
        let bytes: String = self
            .lock()?
            .query_row(
                "SELECT inputs FROM run_inputs JOIN controls USING(run) WHERE run=?1 AND binding=?2",
                params![run_id, digest((recipe, host_revision))?],
                |r| r.get(0),
            )
            .context("missing saved inputs or changed configuration")?;
        let state = self.inspect(run_id)?;
        if matches!(
            state.status,
            RunStatus::Paused | RunStatus::Rejected | RunStatus::Completed
        ) {
            return Ok(state);
        }
        let inputs = serde_json::from_str(&bytes)?;
        let steps = Steps {
            journal: self,
            run_id,
            runner,
        };
        match runtime::execute(recipe, &inputs, &steps) {
            Ok(output) => {
                self.lock()?.execute(
                    "UPDATE runs SET output=?1 WHERE id=?2 AND output IS NULL
                     AND EXISTS(SELECT 1 FROM controls WHERE run=?2 AND paused=0)
                     AND NOT EXISTS(SELECT 1 FROM rejected WHERE run=?2)",
                    params![output, run_id],
                )?;
            }
            Err(error) if error.is::<Suspended>() => (),
            Err(error) => return Err(error).with_context(|| format!("run {run_id} incomplete")),
        }
        self.inspect(run_id)
    }

    pub fn output(&self, run_id: &str) -> Result<Option<String>> {
        Ok(self
            .lock()?
            .query_row("SELECT output FROM runs WHERE id=?1", [run_id], |r| r.get(0))?)
    }

    fn result_path(&self, attempt: i64) -> PathBuf {
        let mut path = self.path.as_os_str().to_owned();
        path.push(format!(".{attempt}.stdout"));
        path.into()
    }

    /// Locate the active attempt's retained stdout only after its output has been reconciled.
    pub fn reconciled_result(&self, run_id: &str, occurrence: &str) -> Result<Option<(PathBuf, String)>> {
        let result = self
            .lock()?
            .query_row(
                "SELECT attempts.id,steps.output FROM steps JOIN attempts USING(run,occurrence)
             WHERE run=?1 AND occurrence=?2 AND release_reason IS NULL AND steps.output IS NOT NULL",
                params![run_id, occurrence],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(result.map(|(attempt, output)| (self.result_path(attempt), output)))
    }

    pub fn release(&self, run_id: &str, occurrence: &str, attempt: i64, evidence: &str) -> Result<()> {
        ensure!(!evidence.trim().is_empty(), "missing evidence of non-dispatch");
        let mut connection = self.lock()?;
        let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = db.execute(
            "UPDATE attempts SET release_reason=?4 WHERE run=?1 AND occurrence=?2 AND id=?3 AND release_reason IS NULL",
            params![run_id, occurrence, attempt, evidence],
        )?;
        ensure!(changed == 1, "attempt does not match");
        let changed = db.execute(
            "DELETE FROM steps WHERE run=?1 AND occurrence=?2 AND output IS NULL",
            params![run_id, occurrence],
        )?;
        ensure!(changed == 1, "no unresolved occurrence");
        db.commit()?;
        Ok(())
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
    runner: &'a dyn Dispatch,
}

impl Runner for Steps<'_> {
    fn interact(&self, key: &str, kind: InteractionKind) -> Result<Reply> {
        controls::interact(self.journal, self.run_id, key, kind)
    }

    fn winner(&self, key: &str, candidate: Option<&str>) -> Result<Option<String>> {
        controls::winner(self.journal, self.run_id, key, candidate)
    }

    fn settled(&self, key: &str) -> Result<()> {
        let unresolved: Option<(String, i64)> = self
            .journal
            .lock()?
            .query_row(
                "SELECT occurrence,attempts.id FROM steps JOIN attempts USING(run,occurrence)
            WHERE run=?1 AND instr(occurrence,?2||'/')=1 AND output IS NULL AND release_reason IS NULL LIMIT 1",
                params![self.run_id, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((occurrence, attempt)) = unresolved {
            anyhow::bail!("{occurrence} attempt {attempt} requires reconciliation");
        }
        Ok(())
    }

    fn run(&self, request: &Request) -> Result<String> {
        let fingerprint = digest(request)?;
        let attempt = {
            let mut connection = self.journal.lock()?;
            let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            controls::active(&db, self.run_id, &request.key)?;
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
                if let Some(output) = saved.context("step request changed")? {
                    return Ok(output);
                }
            }
            db.execute(
                "INSERT OR IGNORE INTO attempts(run,occurrence) VALUES (?1,?2)",
                params![self.run_id, request.key],
            )?;
            let attempt: i64 = db.query_row(
                "SELECT id FROM attempts WHERE run=?1 AND occurrence=?2 AND release_reason IS NULL",
                params![self.run_id, request.key],
                |r| r.get(0),
            )?;
            db.commit()?;
            ensure!(
                claimed == 1,
                "{} attempt {attempt} is running or requires reconciliation",
                request.key
            );
            attempt
        };
        let path = self.journal.result_path(attempt);
        let mut options = OpenOptions::new();
        options.create_new(true).read(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let stdout = match options.open(&path) {
            Ok(file) => file,
            Err(error) => {
                self.journal
                    .release(self.run_id, &request.key, attempt, "result file unavailable")?;
                return Err(error).context("create private result file");
            }
        };
        match self.runner.dispatch(request, stdout) {
            Ok(output) => {
                self.journal.reconcile(self.run_id, &request.key, &output)?;
                let _ = std::fs::remove_file(path);
                Ok(output)
            }
            Err(DispatchError::NotStarted(error)) => {
                self.journal
                    .release(self.run_id, &request.key, attempt, "agent did not start")?;
                let _ = std::fs::remove_file(path);
                Err(error).with_context(|| format!("{} did not start, retry the delivery", request.key))
            }
            Err(DispatchError::Uncertain(error)) => {
                Err(error).with_context(|| format!("{} attempt {attempt} requires reconciliation", request.key))
            }
        }
    }
}
