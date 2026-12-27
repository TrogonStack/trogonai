use super::Engine;
use crate::{
    api,
    catalog::{self, Answer, Work},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, params};
use trogon_workflows::journal::{Interaction, InteractionKind};

pub(super) fn queue(db: &Connection, id: &str, work: &Work) -> Result<()> {
    db.execute(
        "UPDATE jobs SET status='queued',work=?2,decision=?3,subject='',error='' WHERE id=?1",
        params![id, serde_json::to_string(work)?, catalog::revision()],
    )?;
    Ok(())
}

pub(super) fn targeted(pending: &[Interaction]) -> Result<&Interaction> {
    pending
        .iter()
        .find(|i| !matches!(i.kind, InteractionKind::Watch { .. }))
        .or_else(|| pending.first())
        .context("no pending interaction")
}

impl Engine {
    pub fn control(&self, actor: &str, p: api::ControlRunRequest) -> Result<api::Run> {
        let mut conn = self.catalog.lock()?;
        let db = conn.transaction()?;
        let run = catalog::get(&db, &p.id)?;
        ensure!(
            !p.revision.is_empty() && p.revision == run.decision_revision,
            "stale decision"
        );
        let action = p.action.as_str();
        catalog::audit(&db, actor, action, &p.id, &p.revision)?;
        match (run.status.as_str(), action) {
            ("queued", "pause") => {
                db.execute(
                    "UPDATE jobs SET status='paused', decision=?2 WHERE id=?1",
                    params![p.id, catalog::revision()],
                )?;
            }
            ("running", "pause") => {
                self.journal.pause(&p.id)?;
                db.execute(
                    "UPDATE jobs SET decision=?2,subject='Pausing after active steps' WHERE id=?1",
                    params![p.id, catalog::revision()],
                )?;
            }
            ("paused", "resume") | ("failed", "resume") => {
                if let Ok(state) = self.journal.inspect(&p.id)
                    && state.status == trogon_workflows::journal::RunStatus::Paused
                {
                    self.journal.resume(&p.id)?;
                }
                db.execute(
                    "UPDATE jobs SET status='queued',decision=?2,subject='',error='' WHERE id=?1",
                    params![p.id, catalog::revision()],
                )?;
            }
            ("publication", "publish" | "reject") => queue(&db, &p.id, &Work::Publish(action == "publish"))?,
            ("approval" | "waiting", "approve" | "reject" | "respond") => {
                let state = self.journal.inspect(&p.id)?;
                let item = targeted(&state.pending)?;
                let work = match (&item.kind, action) {
                    (InteractionKind::Delivery { .. }, "approve") => Work::Approved(item.revision.clone()),
                    _ => {
                        let answer = match (&item.kind, action) {
                            (InteractionKind::Approval { .. } | InteractionKind::RepeatLimit, "approve") => {
                                Answer::Accept
                            }
                            (_, "reject") => Answer::Decline,
                            (InteractionKind::Completion { .. }, "respond")
                                if !p.value.trim().is_empty() && p.value.len() <= 1_048_576 =>
                            {
                                Answer::Text(p.value)
                            }
                            _ => bail!("wrong interaction type"),
                        };
                        Work::Decide {
                            occurrence: item.occurrence.clone(),
                            revision: item.revision.clone(),
                            answer,
                        }
                    }
                };
                queue(&db, &p.id, &work)?;
            }
            _ => bail!("action not allowed in current state"),
        }
        let updated = catalog::get(&db, &p.id)?;
        db.commit()?;
        Ok(updated)
    }
}
