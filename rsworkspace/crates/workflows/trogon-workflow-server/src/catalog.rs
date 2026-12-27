use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogon_workflows::{
    activation::Event,
    host::Host,
    recipe::{self, Recipe},
};
use ulid::Ulid;

use crate::api::{Run, SaveWorkflowRequest, StartRunRequest, Step, Workflow};

pub struct Catalog {
    db: Mutex<Connection>,
    _lease: File,
    pub home: PathBuf,
    pub host: Host,
    pub profile: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
pub enum Trigger {
    Manual { id: String, inputs: Value },
    Delivery(Event),
}

#[derive(Serialize, Deserialize)]
pub enum Work {
    Start,
    Approved(String),
    Continue,
    Decide {
        occurrence: String,
        revision: String,
        answer: Answer,
    },
    Signal {
        occurrence: String,
        revision: String,
        event: Event,
    },
    Publish(bool),
}

#[derive(Serialize, Deserialize)]
pub enum Answer {
    Accept,
    Decline,
    Text(String),
}

pub struct Job {
    pub id: String,
    pub plan: Recipe,
    pub trigger: Trigger,
    pub profile: String,
    pub work: Work,
}

pub fn digest(value: impl Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&value)?)))
}

pub fn revision() -> String {
    Ulid::generate().to_string()
}

pub fn audit(db: &Connection, actor: &str, action: &str, target: &str, version: &str) -> Result<()> {
    db.execute(
        "INSERT INTO activity VALUES (datetime('now'),?1,?2,?3,?4)",
        params![actor, action, target, version],
    )?;
    Ok(())
}

fn definition(row: &Row<'_>) -> rusqlite::Result<Workflow> {
    Ok(Workflow {
        name: row.get(0)?,
        recipe: row.get(1)?,
        revision: row.get(2)?,
        enabled: row.get(3)?,
        ..Default::default()
    })
}

fn summary(row: &Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        id: row.get(0)?,
        workflow: row.get(1)?,
        revision: row.get(2)?,
        status: row.get(3)?,
        created_at: row.get(4)?,
        decision_revision: row.get(5)?,
        error: row.get(6)?,
        ..Default::default()
    })
}

pub fn get(db: &Connection, id: &str) -> Result<Run> {
    let mut run = db.query_row(
        "SELECT id,name,version,status,created,decision,error,subject,output FROM jobs WHERE id=?1",
        [id],
        |row| {
            let mut run = summary(row)?;
            run.subject = row.get(7)?;
            run.output = row.get(8)?;
            Ok(run)
        },
    )?;
    let mut query = db.prepare("SELECT occurrence,status,output,session FROM sessions WHERE run=?1 ORDER BY rowid")?;
    run.steps = query
        .query_map([id], |row| {
            Ok(Step {
                key: row.get(0)?,
                status: row.get(1)?,
                output: row.get(2)?,
                session_id: row.get(3)?,
                ..Default::default()
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(run)
}

pub fn valid_name(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl Catalog {
    pub fn open(root: &Path, tenant: &str, host: Host, identity: Value) -> Result<Self> {
        ensure!(root.is_absolute() && valid_name(tenant), "invalid tenant or state path");
        let home = root.join(tenant);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(&home)?;
        ensure!(home.symlink_metadata()?.is_dir(), "invalid tenant directory");
        #[cfg(unix)]
        ensure!(
            std::os::unix::fs::PermissionsExt::mode(&home.metadata()?.permissions()) & 0o077 == 0,
            "tenant directory must be private"
        );
        let lease = File::options()
            .create(true)
            .append(true)
            .open(home.join("worker.lock"))?;
        lease.try_lock().context("tenant already has a worker")?;
        let db = Connection::open(home.join("catalog.sqlite"))?;
        db.execute_batch(include_str!("schema.sql"))?;
        let profile = digest((tenant, &host, identity))?;
        Ok(Self {
            db: Mutex::new(db),
            _lease: lease,
            home,
            host,
            profile,
        })
    }

    pub fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db.lock().map_err(|_| anyhow::anyhow!("catalog unavailable"))
    }

    pub fn list(&self) -> Result<Vec<Workflow>> {
        let db = self.lock()?;
        let mut q = db.prepare("SELECT name,recipe,version,enabled FROM definitions ORDER BY name")?;
        Ok(q.query_map([], definition)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save(&self, actor: &str, p: SaveWorkflowRequest) -> Result<Workflow> {
        ensure!(
            valid_name(&p.name) && p.recipe.len() <= 1_048_576,
            "invalid name or recipe size"
        );
        let dir = tempfile::tempdir_in(&self.home)?;
        let path = dir.path().join("root.workflow.yaml");
        fs::write(&path, &p.recipe)?;
        let includes = self.home.join("recipes");
        let bundles = self.home.join("bundled");
        let plan = recipe::RecipePaths {
            search: includes.is_dir().then_some(includes).into_iter().collect(),
            bundled: bundles.is_dir().then_some(bundles),
        }
        .load(&path)?;
        ensure!(plan.name == p.name, "workflow name mismatch");
        self.host.admit(&plan.nodes)?;
        let mut conn = self.lock()?;
        let db = conn.transaction()?;
        let current: Option<String> = db
            .query_row("SELECT version FROM definitions WHERE name=?1", [&p.name], |r| r.get(0))
            .optional()?;
        ensure!(
            current.as_deref().unwrap_or_default() == p.expected_revision,
            "definition changed"
        );
        let version = revision();
        db.execute("INSERT INTO definitions VALUES (?1,?2,?3,?4,?5)
           ON CONFLICT(name) DO UPDATE SET recipe=excluded.recipe,version=excluded.version,enabled=excluded.enabled,plan=excluded.plan",
           params![p.name,p.recipe,version,p.enabled,serde_json::to_string(&plan)?])?;
        audit(&db, actor, "save", &p.name, &version)?;
        db.commit()?;
        Ok(Workflow {
            name: p.name,
            recipe: p.recipe,
            revision: version,
            enabled: p.enabled,
            ..Default::default()
        })
    }

    pub fn delete(&self, actor: &str, name: &str, expected: &str) -> Result<()> {
        let mut conn = self.lock()?;
        let db = conn.transaction()?;
        ensure!(
            db.execute(
                "DELETE FROM definitions WHERE name=?1 AND version=?2",
                params![name, expected]
            )? == 1,
            "definition changed"
        );
        audit(&db, actor, "delete", name, expected)?;
        db.commit()?;
        Ok(())
    }

    pub fn start(&self, actor: &str, p: StartRunRequest) -> Result<Run> {
        ensure!(
            !p.request_id.trim().is_empty() && p.request_id.len() <= 256 && p.inputs_json.len() <= 1_048_576,
            "invalid request"
        );
        let inputs: Value = serde_json::from_str(&p.inputs_json)?;
        let mut conn = self.lock()?;
        let db = conn.transaction()?;
        let id = digest((&p.name, "manual", &p.request_id))?;
        let previous: Option<(String, String)> = db
            .query_row("SELECT version,trigger FROM jobs WHERE id=?1", [&id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let trigger = Trigger::Manual {
            id: p.request_id,
            inputs: inputs.clone(),
        };
        if let Some((version, saved)) = previous {
            ensure!(
                version == p.revision && serde_json::from_str::<Trigger>(&saved)? == trigger,
                "request id reused"
            );
            return get(&db, &id);
        }
        let raw: String = db.query_row(
            "SELECT plan FROM definitions WHERE name=?1 AND version=?2",
            params![p.name, p.revision],
            |r| r.get(0),
        )?;
        let plan: Recipe = serde_json::from_str(&raw)?;
        ensure!(
            inputs
                .as_object()
                .is_some_and(|m| m.len() == plan.inputs.len() && plan.inputs.keys().all(|k| m.contains_key(k))),
            "input names must match"
        );
        self.host.admit(&plan.nodes)?;
        self.enqueue(&db, &id, &p.revision, &raw, &serde_json::to_string(&trigger)?)?;
        audit(&db, actor, "start", &id, &p.revision)?;
        let run = get(&db, &id)?;
        db.commit()?;
        Ok(run)
    }

    pub fn enqueue(&self, db: &Connection, id: &str, version: &str, plan: &str, trigger: &str) -> Result<()> {
        db.execute(
            "INSERT INTO jobs(id,name,version,plan,trigger,profile,status,decision,work,created)
            VALUES (?1,json_extract(?2,'$.name'),?3,?2,?4,?5,'queued',?6,?7,?8)",
            params![
                id,
                plan,
                version,
                trigger,
                self.profile,
                revision(),
                serde_json::to_string(&Work::Start)?,
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn history(&self, name: &str) -> Result<Vec<Run>> {
        let db = self.lock()?;
        let mut q=db.prepare("SELECT id,name,version,status,created,decision,error FROM jobs WHERE ?1='' OR name=?1 ORDER BY rowid DESC LIMIT 200")?;
        Ok(q.query_map([name], summary)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn read(&self, id: &str) -> Result<Run> {
        let db = self.lock()?;
        get(&db, id)
    }

    pub fn claim(&self) -> Result<Option<Job>> {
        let mut conn = self.lock()?;
        let db = conn.transaction()?;
        let Some((id, plan, trigger, profile, work)) = db
            .query_row(
                "SELECT id,plan,trigger,profile,work FROM jobs WHERE status='queued' ORDER BY rowid LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        let job = Job {
            id,
            plan: serde_json::from_str(&plan)?,
            trigger: serde_json::from_str(&trigger)?,
            profile,
            work: serde_json::from_str(&work)?,
        };
        db.execute(
            "UPDATE jobs SET status='running',decision=?2,error='' WHERE id=?1",
            params![job.id, revision()],
        )?;
        db.commit()?;
        Ok(Some(job))
    }
}
