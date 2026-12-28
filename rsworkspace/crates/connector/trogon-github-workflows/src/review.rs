use ReviewDecision::{Approve, Publish, Reject};
use ReviewStatus::{Approved, Published, Publishing, Rejected};
use std::num::NonZeroU64;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use async_nats::HeaderMap;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_workflows::activation::Connector;

use crate::{GitHub, Review, Transport, api, commit, positive};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ReviewDecision {
    Reject,
    Approve,
    Publish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum ReviewStatus {
    Rejected,
    Approved,
    /// The POST may have reached GitHub. Replays never dispatch another POST.
    Publishing,
    Published {
        review_id: u64,
    },
}

pub fn draft_sha256(draft: &str) -> String {
    hex::encode(Sha256::digest(draft.as_bytes()))
}

impl GitHub {
    pub fn review_status(&self, journal: &Path, review: Review<'_>) -> Result<Option<ReviewStatus>> {
        Target::verify(self, review)?.status(&open(journal)?)
    }

    /// Call on a blocking thread after authorizing the operator for this run.
    /// Keep one durable, private journal per tenant across restarts and workers.
    pub fn decide_review(&self, journal: &Path, review: Review<'_>, decision: ReviewDecision) -> Result<ReviewStatus> {
        decide(self, journal, review, decision)
    }
}

fn open(journal: &Path) -> Result<Connection> {
    ensure!(journal.is_absolute(), "use an absolute review journal path");
    #[cfg(unix)]
    {
        if !journal.try_exists()? {
            std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(journal)?;
        }
        let meta = journal.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.permissions().mode() & 0o077 == 0,
            "expected a private review journal"
        );
    }
    let db = Connection::open_with_flags(
        journal,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch(
        "PRAGMA synchronous=FULL;
         CREATE TABLE IF NOT EXISTS github_reviews(
             run_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, status TEXT NOT NULL);",
    )?;
    Ok(db)
}

struct Target<'a> {
    run_id: &'a str,
    number: NonZeroU64,
    fingerprint: String,
}

impl<'a> Target<'a> {
    fn verify(client: &impl Connector, review: Review<'a>) -> Result<Self> {
        let event = review.event;
        let payload = &event.payload;
        ensure!(!review.run_id.trim().is_empty(), "missing review run");
        ensure!(
            client
                .decode(&event.id, &HeaderMap::new(), &serde_json::to_vec(payload)?)?
                .as_ref()
                == Some(event),
            "review event does not match connector"
        );
        ensure!(
            commit(&payload["pull_request"]["head"]["sha"])? == review.head_sha,
            "review head changed"
        );
        ensure!(
            !review.draft.trim().is_empty() && draft_sha256(review.draft) == review.draft_sha256,
            "missing or changed draft"
        );
        let fingerprint = hex::encode(Sha256::digest(serde_json::to_vec(&(event, review.draft_sha256))?));
        Ok(Self {
            run_id: review.run_id,
            number: positive(&payload["number"])?,
            fingerprint,
        })
    }

    fn status(&self, db: &Connection) -> Result<Option<ReviewStatus>> {
        let row: Option<(String, String)> = db
            .query_row(
                "SELECT fingerprint,status FROM github_reviews WHERE run_id=?1",
                [self.run_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((fingerprint, status)) = row else {
            return Ok(None);
        };
        ensure!(
            fingerprint == self.fingerprint,
            "review bound to different event or draft"
        );
        Ok(Some(serde_json::from_str(&status)?))
    }

    fn record(&self, db: &Connection, status: ReviewStatus) -> Result<()> {
        let changed = db.execute(
            "INSERT INTO github_reviews VALUES (?1,?2,?3)
             ON CONFLICT(run_id) DO UPDATE SET status=excluded.status WHERE fingerprint=excluded.fingerprint",
            params![self.run_id, self.fingerprint, serde_json::to_string(&status)?],
        )?;
        ensure!(changed == 1, "review binding changed");
        Ok(())
    }
}

pub(crate) fn decide(
    client: &GitHub<impl Transport>,
    journal: &Path,
    review: Review<'_>,
    decision: ReviewDecision,
) -> Result<ReviewStatus> {
    let target = Target::verify(client, review)?;
    let mut db = open(journal)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = target.status(&tx)?;
    let next = match (current, decision) {
        (None, Approve) => Approved,
        (None | Some(Approved), Reject) => Rejected,
        (Some(Rejected), Reject) => return Ok(Rejected),
        (Some(status @ (Approved | Publishing | Published { .. })), Approve)
        | (Some(status @ (Publishing | Published { .. })), Publish) => return Ok(status),
        (Some(Approved), Publish) => Publishing,
        _ => bail!("review decision conflicts with stored approval or rejection"),
    };
    if next != Publishing {
        target.record(&tx, next)?;
        tx.commit()?;
        return Ok(next);
    }
    tx.commit()?;

    let url = format!(
        "https://api.github.com/repos/{}/pulls/{}",
        client.repository, target.number
    );
    api::verify_head(&client.transport, &url, client.repository_id, target.number, review)?;

    // Commit the reservation before sending. Never release it on an ambiguous response.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match target.status(&tx)? {
        Some(Approved) => target.record(&tx, Publishing)?,
        Some(status @ (Publishing | Published { .. })) => return Ok(status),
        _ => bail!("review approval withdrawn"),
    }
    tx.commit()?;
    let review_id = api::post_review(&client.transport, &url, review)
        .context("publication uncertain, inspect GitHub before taking further action")?;
    let published = Published {
        review_id: review_id.get(),
    };
    target.record(&db, published)?;
    Ok(published)
}
