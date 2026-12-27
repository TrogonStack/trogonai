use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Journal, digest};
use crate::activation::Event;
use crate::constants::MAX_BYTES;
use crate::runtime::{InteractionKind, Reply, Suspended};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunState {
    pub run_id: String,
    pub status: RunStatus,
    pub pending: Vec<Interaction>,
    pub output: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Waiting,
    Paused,
    Rejected,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Interaction {
    pub occurrence: String,
    pub revision: String,
    pub kind: InteractionKind,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Timeout {
    outcome: &'static str,
    idle_timeout_sec: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    Reject,
    Input(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Activity {
    outcome: WatchOutcome,
    payload: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum WatchOutcome {
    NewActivity,
    TerminalState,
}

pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS controls(
            run TEXT PRIMARY KEY REFERENCES runs(id), binding TEXT NOT NULL, event TEXT,
            paused INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS rejected(run TEXT PRIMARY KEY, occurrence TEXT NOT NULL, revision TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS interactions(
            run TEXT REFERENCES runs(id), occurrence TEXT NOT NULL, revision TEXT NOT NULL,
            kind TEXT NOT NULL, response TEXT, deadline INTEGER, PRIMARY KEY(run,occurrence));
        CREATE TABLE IF NOT EXISTS signals(
            run TEXT REFERENCES runs(id), source TEXT NOT NULL, delivery TEXT NOT NULL,
            occurrence TEXT NOT NULL, fingerprint TEXT NOT NULL, PRIMARY KEY(run,source,delivery));
        CREATE TABLE IF NOT EXISTS winners(
            run TEXT REFERENCES runs(id), occurrence TEXT NOT NULL, branch TEXT NOT NULL,
            PRIMARY KEY(run,occurrence));",
    )?;
    Ok(())
}

fn read_state(db: &Connection, id: &str) -> Result<RunState> {
    let (output, paused, rejected, delivery): (Option<String>, bool, bool, Option<String>) = db.query_row(
        "SELECT runs.output, coalesce(controls.paused,0), rejected.run IS NOT NULL,
                CASE WHEN runs.id IS NULL THEN pending.event END
         FROM (SELECT ?1 AS id) AS target LEFT JOIN runs ON runs.id=target.id
         LEFT JOIN pending ON pending.id=target.id LEFT JOIN controls ON controls.run=target.id
         LEFT JOIN rejected ON rejected.run=target.id WHERE runs.id IS NOT NULL OR pending.id IS NOT NULL",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let mut pending = Vec::new();
    let status = if rejected {
        RunStatus::Rejected
    } else if output.is_some() {
        RunStatus::Completed
    } else {
        if let Some(bytes) = delivery {
            let approval = serde_json::from_str::<Event>(&bytes)?
                .approval
                .context("missing delivery approval")?;
            pending.push(Interaction {
                occurrence: "/".into(),
                revision: approval.revision,
                kind: InteractionKind::Delivery {
                    subject: approval.subject,
                },
            });
        } else {
            let mut query = db.prepare("SELECT occurrence,revision,kind FROM interactions WHERE run=?1 AND response IS NULL ORDER BY occurrence")?;
            let mut rows = query.query([id])?;
            while let Some(row) = rows.next()? {
                pending.push(Interaction {
                    occurrence: row.get(0)?,
                    revision: row.get(1)?,
                    kind: serde_json::from_str(&row.get::<_, String>(2)?)?,
                });
            }
        }
        if paused {
            RunStatus::Paused
        } else if pending.is_empty() {
            RunStatus::Running
        } else {
            RunStatus::Waiting
        }
    };
    Ok(RunState {
        run_id: id.to_owned(),
        status,
        pending,
        output,
    })
}

fn pending_kind(db: &Connection, id: &str, key: &str, revision: &str) -> Result<InteractionKind> {
    let state = read_state(db, id)?;
    ensure!(state.status == RunStatus::Waiting, "run is not awaiting a decision");
    state
        .pending
        .into_iter()
        .find(|item| item.occurrence == key && item.revision == revision)
        .map(|item| item.kind)
        .context("unknown or stale interaction")
}

fn respond(db: &Connection, id: &str, key: &str, reply: Reply) -> Result<()> {
    let changed = db.execute(
        "UPDATE interactions SET response=?3 WHERE run=?1 AND occurrence=?2
         AND response IS NULL AND (deadline IS NULL OR deadline>unixepoch())",
        params![id, key, serde_json::to_string(&reply)?],
    )?;
    ensure!(changed == 1, "interaction expired or already resolved");
    Ok(())
}

impl Journal {
    /// Runs whose next replay can settle a watch without contacting an agent.
    pub fn expired_watches(&self) -> Result<Vec<String>> {
        let db = self.lock()?;
        let mut query = db.prepare(
            "SELECT DISTINCT run FROM interactions JOIN runs ON run=runs.id
          WHERE deadline<=unixepoch() AND response IS NULL AND runs.output IS NULL
            AND NOT EXISTS(SELECT 1 FROM rejected WHERE rejected.run=runs.id)",
        )?;
        Ok(query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn watch_expired(&self, run_id: &str, occurrence: &str, revision: &str) -> Result<bool> {
        Ok(self.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM interactions WHERE run=?1 AND occurrence=?2
             AND revision=?3 AND deadline<=unixepoch() AND response IS NULL)",
            params![run_id, occurrence, revision],
            |row| row.get(0),
        )?)
    }

    pub fn inspect(&self, run_id: &str) -> Result<RunState> {
        let mut connection = self.lock()?;
        let db = connection.transaction()?;
        read_state(&db, run_id)
    }

    pub fn completed_event(&self, run_id: &str) -> Result<Event> {
        let bytes: String = self.lock()?.query_row(
            "SELECT coalesce(controls.event,pending.event) FROM runs
             LEFT JOIN controls ON controls.run=runs.id LEFT JOIN pending ON pending.id=runs.id
             WHERE runs.id=?1 AND runs.output IS NOT NULL AND runs.source!='manual'",
            [run_id],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&bytes)?)
    }

    pub fn pause(&self, run_id: &str) -> Result<()> {
        self.set_pause(run_id, true)
    }
    pub fn resume(&self, run_id: &str) -> Result<()> {
        self.set_pause(run_id, false)
    }

    fn set_pause(&self, id: &str, paused: bool) -> Result<()> {
        let changed = self.lock()?.execute(
            "UPDATE controls SET paused=?2 WHERE run=?1 AND NOT EXISTS(SELECT 1 FROM rejected WHERE run=?1)
             AND EXISTS(SELECT 1 FROM runs WHERE id=?1 AND output IS NULL)",
            params![id, paused],
        )?;
        ensure!(changed == 1, "expected an active run");
        Ok(())
    }

    pub fn decide(&self, run_id: &str, occurrence: &str, revision: &str, decision: Decision) -> Result<()> {
        let mut connection = self.lock()?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let kind = pending_kind(&db, run_id, occurrence, revision)?;
        match (kind, decision) {
            (_, Decision::Reject) => {
                db.execute(
                    "INSERT INTO rejected VALUES(?1,?2,?3)",
                    params![run_id, occurrence, revision],
                )?;
            }
            (InteractionKind::Approval { .. } | InteractionKind::RepeatLimit, Decision::Approve) => {
                respond(&db, run_id, occurrence, Reply::Approved)?
            }
            (InteractionKind::Completion { .. }, Decision::Input(input)) => {
                ensure!(!input.trim().is_empty() && input.len() <= MAX_BYTES, "invalid guidance");
                respond(&db, run_id, occurrence, Reply::Input(input))?;
            }
            _ => bail!("decision does not match the interaction"),
        }
        db.commit()?;
        Ok(())
    }

    /// The caller must authenticate the producer and authorize this exact run and watch.
    pub fn signal(&self, run_id: &str, occurrence: &str, revision: &str, event: &Event) -> Result<()> {
        event.validate()?;
        ensure!(
            event.approval.is_none(),
            "watch events cannot grant or require approval"
        );
        let fingerprint = digest((occurrence, revision, event))?;
        let mut connection = self.lock()?;
        let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let saved: Option<String> = db
            .query_row(
                "SELECT fingerprint FROM signals WHERE run=?1 AND source=?2 AND delivery=?3",
                params![run_id, event.source, event.id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(saved) = saved {
            ensure!(saved == fingerprint, "conflicting watch delivery");
            return Ok(());
        }
        let InteractionKind::Watch { handler, .. } = pending_kind(&db, run_id, occurrence, revision)? else {
            bail!("not a watch")
        };
        ensure!(handler == event.source, "wrong watch source");
        let activity: Activity = serde_json::from_value(event.payload.clone())?;
        let output = match activity.payload {
            Value::String(text) => text,
            other => other.to_string(),
        };
        ensure!(output.len() <= MAX_BYTES, "watch payload too large");
        respond(
            &db,
            run_id,
            occurrence,
            Reply::Activity {
                output,
                terminal: matches!(activity.outcome, WatchOutcome::TerminalState),
            },
        )?;
        db.execute(
            "INSERT INTO signals VALUES(?1,?2,?3,?4,?5)",
            params![run_id, event.source, event.id, occurrence, fingerprint],
        )?;
        db.commit()?;
        Ok(())
    }
}

pub(super) fn active(db: &Connection, id: &str, key: &str) -> Result<()> {
    let allowed: bool = db.query_row(
        "SELECT NOT paused AND runs.output IS NULL
        AND NOT EXISTS(SELECT 1 FROM rejected WHERE run=?1)
        AND NOT EXISTS(SELECT 1 FROM winners WHERE run=?1
            AND instr(?2||'/',occurrence||'/')=1 AND instr(?2||'/',occurrence||'/'||branch||'/')!=1)
        FROM controls JOIN runs ON runs.id=controls.run WHERE controls.run=?1",
        params![id, key],
        |row| row.get(0),
    )?;
    ensure!(allowed, Suspended);
    Ok(())
}

pub(super) fn interact(journal: &Journal, id: &str, key: &str, kind: InteractionKind) -> Result<Reply> {
    let mut connection = journal.lock()?;
    let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    active(&db, id, key)?;
    let revision = digest((id, key, &kind))?;
    let timeout = match &kind {
        InteractionKind::Watch { idle_timeout_sec, .. } => idle_timeout_sec.map(i64::try_from).transpose()?,
        _ => None,
    };
    db.execute(
        "INSERT INTO interactions VALUES(?1,?2,?3,?4,NULL,unixepoch()+?5) ON CONFLICT DO NOTHING",
        params![id, key, revision, serde_json::to_string(&kind)?, timeout],
    )?;
    if let Some(seconds) = timeout {
        let output = serde_json::to_string(&Timeout {
            outcome: "idle-timeout",
            idle_timeout_sec: seconds,
        })?;
        db.execute(
            "UPDATE interactions SET response=?3 WHERE run=?1 AND occurrence=?2
             AND response IS NULL AND deadline<=unixepoch()",
            params![
                id,
                key,
                serde_json::to_string(&Reply::Activity { output, terminal: true })?
            ],
        )?;
    }
    let response: Option<String> = db
        .query_row(
            "SELECT response FROM interactions WHERE run=?1 AND occurrence=?2 AND revision=?3",
            params![id, key, revision],
            |r| r.get(0),
        )
        .context("interaction changed")?;
    db.commit()?;
    let Some(bytes) = response else { bail!(Suspended) };
    Ok(serde_json::from_str(&bytes)?)
}

pub(super) fn winner(journal: &Journal, id: &str, key: &str, candidate: Option<&str>) -> Result<Option<String>> {
    let mut connection = journal.lock()?;
    let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(branch) = candidate {
        db.execute(
            "INSERT INTO winners VALUES(?1,?2,?3) ON CONFLICT DO NOTHING",
            params![id, key, branch],
        )?;
        db.execute(
            "DELETE FROM interactions WHERE run=?1 AND instr(occurrence,?2||'/')=1 AND response IS NULL",
            params![id, key],
        )?;
    }
    let winner = db
        .query_row(
            "SELECT branch FROM winners WHERE run=?1 AND occurrence=?2",
            params![id, key],
            |r| r.get(0),
        )
        .optional()?;
    db.commit()?;
    Ok(winner)
}
