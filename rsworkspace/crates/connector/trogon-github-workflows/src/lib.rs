mod api;
mod poll;
mod review;

pub use poll::PollResult;
pub use review::{ReviewDecision, ReviewStatus, draft_sha256};

#[cfg(test)]
mod tests;

use std::num::NonZeroU64;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use async_nats::HeaderMap;
use serde_json::Value;
use trogon_workflows::activation::{Approval, Connector, Event};

use api::{GitHubApi, Transport};

use constants::SOURCE;

mod constants;

fn repository_name(raw: &str) -> Result<String> {
    let (owner, name) = raw.split_once('/').context("expected owner/repository")?;
    ensure!(
        !owner.is_empty()
            && owner.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && !matches!(name, "" | "." | "..")
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')),
        "invalid repository name"
    );
    Ok(raw.to_ascii_lowercase())
}

pub struct GitHub<T = GitHubApi> {
    repository: String,
    repository_id: NonZeroU64,
    allow_fork_approval: bool,
    transport: T,
}

impl GitHub {
    pub fn new(
        repository: &str,
        repository_id: NonZeroU64,
        allow_fork_approval: bool,
        token_file: PathBuf,
    ) -> Result<Self> {
        Ok(Self {
            repository: repository_name(repository)?,
            repository_id,
            allow_fork_approval,
            transport: GitHubApi::new(token_file),
        })
    }
}

fn commit(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("missing or invalid commit SHA")
}

fn positive(value: &Value) -> Result<NonZeroU64> {
    value
        .as_u64()
        .and_then(NonZeroU64::new)
        .context("missing or invalid numeric identifier")
}

impl<T: Transport> Connector for GitHub<T> {
    fn identity(&self) -> Value {
        Value::Object(serde_json::Map::from_iter([
            ("source".into(), SOURCE.into()),
            ("repository".into(), self.repository.clone().into()),
            ("repository_id".into(), self.repository_id.get().into()),
            ("allow_fork_approval".into(), self.allow_fork_approval.into()),
        ]))
    }

    fn decode(&self, id: &str, headers: &HeaderMap, body: &[u8]) -> Result<Option<Event>> {
        ensure!(!id.trim().is_empty() && id != "unknown", "missing delivery identity");
        if !headers.is_empty() {
            let mut names = headers
                .iter()
                .filter(|(key, _)| AsRef::<str>::as_ref(*key).eq_ignore_ascii_case("X-GitHub-Event"))
                .flat_map(|(_, values)| values);
            ensure!(
                names.next().is_some_and(|v| v.as_str() == "pull_request") && names.next().is_none(),
                "invalid GitHub event header"
            );
        }
        let payload: Value = serde_json::from_slice(body).map_err(|_| anyhow::anyhow!("invalid webhook body"))?;
        let repository = &payload["repository"];
        let name = repository["full_name"].as_str().context("missing repository name")?;
        if !name.eq_ignore_ascii_case(&self.repository) || positive(&repository["id"])? != self.repository_id {
            return Ok(None);
        }
        ensure!(
            payload["action"].as_str().is_some_and(|v| !v.is_empty()),
            "missing action"
        );
        let number = positive(&payload["number"])?;
        let pr = &payload["pull_request"];
        let base = &pr["base"];
        ensure!(
            positive(&base["repo"]["id"])? == self.repository_id,
            "pull request base repository mismatch"
        );
        commit(&base["sha"])?;
        let head = &pr["head"];
        let sha = commit(&head["sha"])?;
        if matches!(head.get("repo"), Some(Value::Null)) {
            return Ok(None);
        }
        let approval = if positive(&head["repo"]["id"])? != self.repository_id {
            if !self.allow_fork_approval {
                return Ok(None);
            }
            Some(Approval {
                revision: sha.to_owned(),
                subject: format!("https://github.com/{}/pull/{number}", self.repository),
            })
        } else {
            None
        };
        Ok(Some(Event {
            source: SOURCE.into(),
            id: id.into(),
            payload,
            approval,
        }))
    }

    fn resolve(&self, event: &Event, key: &str) -> Result<Value> {
        ensure!(event.source == SOURCE && key == "diff", "unsupported GitHub context");
        let pr = &event.payload["pull_request"];
        let base = commit(&pr["base"]["sha"])?;
        let head = commit(&pr["head"]["sha"])?;
        api::diff(&self.transport, &self.repository, base, head).map(Value::String)
    }
}

/// The application supplies the completed run, event and output from trusted storage.
/// The human confirms the displayed head and the digest of the exact output bytes.
#[derive(Clone, Copy)]
pub struct Review<'a> {
    pub run_id: &'a str,
    pub event: &'a Event,
    pub draft: &'a str,
    pub head_sha: &'a str,
    pub draft_sha256: &'a str,
}
