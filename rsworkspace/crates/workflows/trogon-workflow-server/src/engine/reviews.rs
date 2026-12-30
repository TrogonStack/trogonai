use std::{num::NonZeroU64, path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde::Deserialize;
use trogon_github_workflows::{GitHub, Review, ReviewDecision, ReviewStatus, draft_sha256};

use super::Engine;
use crate::catalog::{self, Job, Trigger};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubSettings {
    repository: String,
    repository_id: NonZeroU64,
    token_file: PathBuf,
    #[serde(default)]
    allow_fork_approval: bool,
    review_workflow: Option<String>,
}

pub(super) struct Reviews {
    pub(super) client: Arc<GitHub>,
    pub(super) workflow: Option<String>,
}

impl GitHubSettings {
    pub(super) fn connect(self) -> Result<Reviews> {
        ensure!(self.token_file.is_absolute(), "expected absolute token file path");
        let client = Arc::new(GitHub::new(
            &self.repository,
            self.repository_id,
            self.allow_fork_approval,
            self.token_file,
        )?);
        Ok(Reviews {
            client,
            workflow: self.review_workflow,
        })
    }
}

impl Engine {
    pub(super) fn completion(&self, job: &Job, output: &str) -> Result<(&'static str, String)> {
        if self
            .reviews
            .as_ref()
            .is_some_and(|r| r.workflow.as_ref() == Some(&job.plan.name))
            && let Trigger::Delivery(event) = &job.trigger
            && event.source == "github.pull_request"
            && !output.trim().is_empty()
        {
            let payload = &event.payload;
            let repository = payload["repository"]["full_name"]
                .as_str()
                .context("missing repository")?;
            let number = payload["number"].as_u64().context("missing PR number")?;
            let head = payload["pull_request"]["head"]["sha"]
                .as_str()
                .context("missing PR head")?;
            return Ok((
                "publication",
                format!(
                    "https://github.com/{repository}/pull/{number} at {head} · draft SHA-256 {}",
                    draft_sha256(output)
                ),
            ));
        }
        Ok(("completed", String::new()))
    }

    pub(super) fn publish(&self, job: &Job, accepted: bool) -> Result<()> {
        let reviews = self.reviews.as_ref().context("publication disabled")?;
        ensure!(
            reviews.workflow.as_ref() == Some(&job.plan.name),
            "not a review workflow"
        );
        let event = self.journal.completed_event(&job.id)?;
        let draft = self.journal.output(&job.id)?.context("missing draft")?;
        let stored = self.catalog.read(&job.id)?;
        ensure!(
            stored.output == draft && matches!(&job.trigger,Trigger::Delivery(original) if *original==event),
            "draft changed"
        );
        let sha = event.payload["pull_request"]["head"]["sha"]
            .as_str()
            .context("missing PR head")?;
        let digest = draft_sha256(&draft);
        let review = Review {
            run_id: &job.id,
            event: &event,
            draft: &draft,
            head_sha: sha,
            draft_sha256: &digest,
        };
        let path = self.catalog.home.join("reviews.sqlite");
        let status = if accepted {
            reviews.client.decide_review(&path, review, ReviewDecision::Approve)?;
            match reviews.client.decide_review(&path, review, ReviewDecision::Publish) {
                Ok(result) => result,
                Err(error) => {
                    if reviews.client.review_status(&path, review)? != Some(ReviewStatus::Approved) {
                        return Err(error);
                    }
                    let (_, subject) = self.completion(job, &draft)?;
                    let mut db = self.catalog.lock()?;
                    let tx = db.transaction()?;
                    let version = catalog::revision();
                    tx.execute(
                        "UPDATE jobs SET status='publication',subject=?2,decision=?3,
                         error='No review was sent. Check the current head and repository access before approving again.'
                         WHERE id=?1",
                        params![job.id, subject, version],
                    )?;
                    catalog::audit(&tx, "worker", "publication_blocked", &job.id, &version)?;
                    tx.commit()?;
                    return Ok(());
                }
            }
        } else {
            reviews.client.decide_review(&path, review, ReviewDecision::Reject)?
        };
        let (status, subject) = match status {
            ReviewStatus::Rejected => ("rejected", String::new()),
            ReviewStatus::Published { review_id } => ("published", format!("GitHub review {review_id}")),
            _ => anyhow::bail!("publication uncertain"),
        };
        let mut db = self.catalog.lock()?;
        let tx = db.transaction()?;
        let version = catalog::revision();
        tx.execute(
            "UPDATE jobs SET status=?2,subject=?3,decision=?4 WHERE id=?1",
            params![job.id, status, subject, version],
        )?;
        catalog::audit(&tx, "worker", status, &job.id, &version)?;
        tx.commit()?;
        Ok(())
    }
}
