mod checks;
mod discussion;
mod reader;

use std::collections::BTreeSet;
use std::mem;
use std::num::NonZeroU64;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::constants::MAX_WATCH_BYTES;
use crate::{GitHub, Transport, commit, positive};
use checks::Checks;
use discussion::{Discussion, Kind};
use reader::Reader;

/// One blocking read. Persist the cursor and new keys with any delivered activity.
#[derive(Debug)]
pub struct PollResult {
    pub cursor: Value,
    pub new_keys: Vec<String>,
    pub activity: Option<Value>,
    pub terminal: bool,
}

impl GitHub {
    /// Poll a resolved github-pr watch on a blocking thread. Pass the last
    /// successful cursor for this watch, including across repeat iterations.
    /// Look up keys only in the durable history of this run and watch.
    pub fn poll_pull_request(
        &self,
        config: &Value,
        cursor: Option<&Value>,
        seen: impl Fn(&str) -> Result<bool>,
    ) -> Result<PollResult> {
        poll(self, config, cursor, seen)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    url: String,
    #[serde(default)]
    include_own_activity: bool,
    #[serde(default)]
    ignore_authors: Vec<String>,
    poll_interval_sec: Option<u64>,
    command_timeout_sec: Option<NonZeroU64>,
}

impl Config {
    fn number(&self, repository: &str) -> Result<NonZeroU64> {
        ensure!(self.poll_interval_sec.is_none_or(|n| n >= 30), "invalid poll interval");
        let (prefix, suffix) = self.url.rsplit_once('/').context("invalid pull request URL")?;
        let number = suffix.parse::<NonZeroU64>().context("invalid pull request number")?;
        ensure!(
            prefix.eq_ignore_ascii_case(&format!("https://github.com/{repository}/pull"))
                && suffix == number.to_string(),
            "expected a pull request URL for the configured repository"
        );
        Ok(number)
    }
}

#[derive(Serialize)]
enum Key<'a> {
    Failure(&'a str),
    Conflict(&'a str, &'a str),
    Item(Kind, NonZeroU64),
}

impl Key<'_> {
    fn encode(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    repository_id: NonZeroU64,
    number: NonZeroU64,
    delivered: BTreeSet<(Kind, NonZeroU64)>,
    conflicts: BTreeSet<(String, String)>,
    failures: BTreeSet<String>,
}

impl Cursor {
    // Migrate legacy inline keys together with new observations in the caller's transaction.
    fn drain_history(&mut self, keys: &mut Vec<String>) -> Result<()> {
        for key in mem::take(&mut self.failures) {
            keys.push(Key::Failure(&key).encode()?);
        }
        for (head, base) in mem::take(&mut self.conflicts) {
            keys.push(Key::Conflict(&head, &base).encode()?);
        }
        for (kind, id) in mem::take(&mut self.delivered) {
            keys.push(Key::Item(kind, id).encode()?);
        }
        Ok(())
    }

    fn resume(saved: Option<&Value>, repository_id: NonZeroU64, number: NonZeroU64) -> Result<Self> {
        if let Some(saved) = saved {
            let cursor: Self =
                serde_json::from_value(saved.clone()).map_err(|_| anyhow!("invalid GitHub poll cursor"))?;
            ensure!(
                cursor.repository_id == repository_id && cursor.number == number,
                "GitHub poll cursor target changed"
            );
            return Ok(cursor);
        }
        Ok(Self {
            repository_id,
            number,
            delivered: BTreeSet::new(),
            conflicts: BTreeSet::new(),
            failures: BTreeSet::new(),
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Activity<'a> {
    url: &'a str,
    state: &'static str,
    head_sha: Option<&'a str>,
    mergeable: &'static str,
    merge_state_status: String,
    #[serde(flatten)]
    discussion: Discussion,
    #[serde(flatten)]
    checks: Checks,
    backlog: Backlog,
}

#[derive(Default, Serialize)]
struct Backlog {
    remaining: usize,
    #[serde(skip)]
    bytes_left: usize,
}

impl Backlog {
    fn push<T: Serialize>(&mut self, items: &mut Vec<T>, item: T) -> Result<bool> {
        let bytes = serde_json::to_vec(&item)?.len() + usize::from(!items.is_empty());
        if bytes > self.bytes_left {
            self.remaining += 1;
            return Ok(false);
        }
        self.bytes_left -= bytes;
        items.push(item);
        Ok(true)
    }
}

pub(crate) fn poll(
    client: &GitHub<impl Transport>,
    config: &Value,
    saved: Option<&Value>,
    seen: impl Fn(&str) -> Result<bool>,
) -> Result<PollResult> {
    let config: Config = serde_json::from_value(config.clone()).map_err(|_| anyhow!("invalid github-pr config"))?;
    let number = config.number(&client.repository)?;
    let mut cursor = Cursor::resume(saved, client.repository_id, number)?;
    let timeout = config.command_timeout_sec.map_or(30, NonZeroU64::get);
    let reader = Reader::for_poll(&client.transport, &client.repository, timeout);
    let pr = reader.repo(&format!("pulls/{number}"))?;
    let base = &pr["base"];
    ensure!(
        positive(&pr["number"])? == number
            && positive(&base["repo"]["id"])? == client.repository_id
            && base["repo"]["full_name"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&client.repository)),
        "pull request target mismatch"
    );
    let state = match (pr["state"].as_str(), pr["merged"].as_bool()) {
        (Some("open"), Some(false)) => "OPEN",
        (Some("closed"), Some(true)) => "MERGED",
        (Some("closed"), Some(false)) => "CLOSED",
        _ => bail!("invalid pull request state"),
    };
    let terminal = state != "OPEN";
    let head_sha = pr["head"]
        .get("sha")
        .filter(|sha| !sha.is_null())
        .map(commit)
        .transpose()?;
    let mergeable = match pr["mergeable"].as_bool() {
        Some(true) => "MERGEABLE",
        Some(false) => "CONFLICTING",
        None => "UNKNOWN",
    };
    let conflict = if mergeable == "CONFLICTING"
        && let Some(sha) = head_sha
    {
        let base_sha = commit(&base["sha"])?;
        !seen(&Key::Conflict(sha, base_sha).encode()?)? && cursor.conflicts.insert((sha.into(), base_sha.into()))
    } else {
        false
    };
    let mut payload = Activity {
        url: &config.url,
        state,
        head_sha,
        mergeable,
        merge_state_status: pr["mergeable_state"].as_str().unwrap_or("unknown").to_ascii_uppercase(),
        discussion: Discussion::empty(),
        checks: Checks::default(),
        backlog: Backlog::default(),
    };
    // Reserve the envelope and room for the backlog, passing and pending counters to grow.
    let overhead = serde_json::to_vec(&payload)?.len() + 3 * usize::MAX.ilog10() as usize;
    payload.backlog.bytes_left = MAX_WATCH_BYTES
        .checked_sub(overhead)
        .context("GitHub watch metadata too large")?;
    payload.checks = Checks::read(
        &reader,
        head_sha,
        &mut cursor.failures,
        &seen,
        terminal,
        &mut payload.backlog,
    )?;
    let awake = terminal || conflict || payload.checks.failed();
    payload.discussion = Discussion::read(
        &reader,
        &config,
        &mut cursor,
        &seen,
        terminal,
        awake,
        &mut payload.backlog,
    )?;
    let terminal = terminal && payload.backlog.remaining == 0;
    let activity = if awake || payload.discussion.changed() {
        Some(serde_json::to_value(payload)?)
    } else {
        None
    };
    let mut new_keys = Vec::new();
    cursor.drain_history(&mut new_keys)?;
    Ok(PollResult {
        new_keys,
        cursor: serde_json::to_value(cursor)?,
        activity,
        terminal,
    })
}
