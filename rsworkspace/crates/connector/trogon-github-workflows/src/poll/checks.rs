use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::num::NonZeroU64;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Backlog, Key, Reader};
use crate::{Transport, positive};

#[derive(Deserialize)]
struct Check {
    name: String,
    status: String,
    conclusion: Option<String>,
    details_url: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
}

#[derive(Deserialize)]
struct Status {
    context: String,
    state: String,
    target_url: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

impl From<Status> for Check {
    fn from(value: Status) -> Self {
        let pending = value.state == "pending";
        Self {
            name: value.context,
            status: if pending { "pending" } else { "completed" }.into(),
            conclusion: (!pending).then_some(value.state),
            details_url: value.target_url,
            started_at: value.created_at,
            completed_at: value.updated_at,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Failure {
    name: String,
    workflow_name: Option<String>,
    conclusion: String,
    details_url: Option<String>,
    run_id: Option<NonZeroU64>,
    started_at: Option<String>,
    completed_at: Option<String>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Checks {
    new_failed_checks: Vec<Failure>,
    passing_check_count: usize,
    pending_check_count: usize,
}

fn action_run(repository: &str, details: &str) -> Option<NonZeroU64> {
    let (repo, path) = details
        .strip_prefix("https://github.com/")?
        .split_once("/actions/runs/")?;
    if !repo.eq_ignore_ascii_case(repository) {
        return None;
    }
    path.split('/').next()?.parse().ok()
}

struct Run {
    name: Option<String>,
    completed: bool,
}

impl Run {
    fn read(reader: &Reader<impl Transport>, id: NonZeroU64) -> Result<Self> {
        let run = reader.repo(&format!("actions/runs/{id}"))?;
        ensure!(positive(&run["id"])? == id, "GitHub Actions run mismatch");
        Ok(Self {
            name: run["name"].as_str().map(str::to_owned),
            completed: run["status"].as_str().context("missing Actions status")? == "completed",
        })
    }
}

impl Checks {
    pub fn failed(&self) -> bool {
        !self.new_failed_checks.is_empty()
    }

    pub fn read(
        reader: &Reader<impl Transport>,
        head: Option<&str>,
        staged: &mut BTreeSet<String>,
        seen: &impl Fn(&str) -> Result<bool>,
        terminal: bool,
        backlog: &mut Backlog,
    ) -> Result<Self> {
        let mut result = Self::default();
        let Some(head) = head else {
            return Ok(result);
        };
        let mut checks: Vec<Check> = reader.pages(&format!("commits/{head}/check-runs"), Some("check_runs"))?;
        let statuses: Vec<Status> = reader.pages(&format!("commits/{head}/status"), Some("statuses"))?;
        checks.extend(statuses.into_iter().map(Check::from));
        let mut runs = BTreeMap::new();
        for check in checks {
            if check.status != "completed" {
                result.pending_check_count += 1;
                continue;
            }
            let conclusion = check.conclusion.context("missing check conclusion")?;
            match conclusion.as_str() {
                "success" => result.passing_check_count += 1,
                "failure" | "error" | "timed_out" | "action_required" | "startup_failure" => {
                    let key = serde_json::to_vec(&(head, &check.name, &check.details_url, &check.completed_at))?;
                    let key = hex::encode(Sha256::digest(key));
                    if staged.contains(&key) || seen(&Key::Failure(&key).encode()?)? {
                        continue;
                    }
                    let run_id = check
                        .details_url
                        .as_deref()
                        .and_then(|url| action_run(reader.repository, url));
                    let mut workflow_name = None;
                    if let Some(id) = run_id {
                        let run = match runs.entry(id) {
                            Entry::Vacant(entry) => entry.insert(Run::read(reader, id)?),
                            Entry::Occupied(entry) => entry.into_mut(),
                        };
                        if !terminal && !run.completed {
                            continue;
                        }
                        workflow_name = run.name.clone();
                    }
                    let failure = Failure {
                        name: check.name,
                        workflow_name,
                        conclusion: conclusion.to_ascii_uppercase(),
                        details_url: check.details_url,
                        run_id,
                        started_at: check.started_at,
                        completed_at: check.completed_at,
                    };
                    if backlog.push(&mut result.new_failed_checks, failure)? {
                        staged.insert(key);
                    }
                }
                _ => {}
            }
        }
        Ok(result)
    }
}
