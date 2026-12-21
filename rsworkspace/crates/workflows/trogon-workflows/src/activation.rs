use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub source: String,
    pub id: String,
    pub payload: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct On {
    #[serde(rename = "github.pull_request")]
    pull_request: PullRequest,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PullRequest {
    repository: String,
    #[serde(default)]
    repository_id: Option<u64>,
    actions: Vec<String>,
    #[serde(default, deserialize_with = "crate::recipe::unique_map")]
    filters: BTreeMap<String, Value>,
    #[serde(default, deserialize_with = "crate::recipe::unique_map")]
    inputs: BTreeMap<String, String>,
    #[serde(default)]
    forks: ForkPolicy,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ForkPolicy {
    #[default]
    Deny,
    Approval,
}

fn identifier(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn scalar(value: &Value) -> bool {
    matches!(value, Value::Bool(_) | Value::Number(_) | Value::String(_))
}

fn lookup<'a>(payload: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(payload, |current, key| current.get(key))
}

fn repository_id(payload: &Value, path: &str) -> Result<u64> {
    lookup(payload, path)
        .and_then(Value::as_u64)
        .filter(|id| *id > 0)
        .with_context(|| format!("missing or invalid {path}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Match<'a> {
    Ignore,
    RequireApproval(&'a str),
    Run,
}

impl On {
    pub fn input_names(&self) -> impl Iterator<Item = &str> {
        self.pull_request.inputs.keys().map(String::as_str)
    }

    pub fn validate(&self) -> Result<()> {
        let rule = &self.pull_request;
        ensure!(
            rule.repository.split_once('/').is_some_and(|(owner, name)| {
                identifier(owner)
                    && !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b == b'.' || b == b'-' || b == b'_' || b.is_ascii_alphanumeric())
            }),
            "expected a GitHub repository in owner/name form"
        );
        ensure!(rule.repository_id != Some(0), "repository_id must be positive");
        ensure!(
            !rule.actions.is_empty() && rule.actions.iter().all(|action| identifier(action)),
            "at least one GitHub action is required"
        );
        for (path, value) in &rule.filters {
            ensure!(
                path.split('.').all(identifier) && scalar(value),
                "expected an exact scalar filter"
            );
        }
        for (name, path) in &rule.inputs {
            ensure!(
                identifier(name) && path.split('.').all(identifier),
                "invalid event input mapping"
            );
        }
        Ok(())
    }

    pub(crate) fn classify<'a>(&self, event: &'a Event) -> Result<Match<'a>> {
        self.validate()?;
        if event.source != "github.pull_request" {
            return Ok(Match::Ignore);
        }
        ensure!(!event.id.trim().is_empty(), "missing delivery ID");
        let payload = &event.payload;
        let rule = &self.pull_request;
        let name = lookup(payload, "repository.full_name")
            .and_then(Value::as_str)
            .context("missing repository.full_name")?;
        let action = payload
            .get("action")
            .and_then(Value::as_str)
            .context("missing action")?;
        if !name.eq_ignore_ascii_case(&rule.repository)
            || !rule.actions.iter().any(|candidate| candidate == action)
            || !rule
                .filters
                .iter()
                .all(|(path, expected)| lookup(payload, path) == Some(expected))
        {
            return Ok(Match::Ignore);
        }
        let base = repository_id(payload, "repository.id")?;
        if rule.repository_id.is_some_and(|id| id != base) {
            return Ok(Match::Ignore);
        }
        let head = repository_id(payload, "pull_request.head.repo.id")?;
        let sha = lookup(payload, "pull_request.head.sha")
            .and_then(Value::as_str)
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("missing or invalid pull request head SHA")?;
        if base != head {
            match rule.forks {
                ForkPolicy::Deny => return Ok(Match::Ignore),
                ForkPolicy::Approval => return Ok(Match::RequireApproval(sha)),
            }
        }
        Ok(Match::Run)
    }

    pub fn needs_diff(&self) -> bool {
        self.pull_request.inputs.values().any(|path| path == "git.diff")
    }

    /// The caller authenticates the delivery and supplies any approval separately, scoped to this event.
    pub fn activate(&self, event: &Event, approved_head: Option<&str>) -> Result<Option<Value>> {
        self.activate_with_diff(event, approved_head, || {
            anyhow::bail!("git.diff requires a trusted checkout")
        })
    }

    pub fn activate_with_diff(
        &self,
        event: &Event,
        approved_head: Option<&str>,
        diff: impl FnOnce() -> Result<String>,
    ) -> Result<Option<Value>> {
        match self.classify(event)? {
            Match::Ignore => return Ok(None),
            Match::RequireApproval(sha) => {
                ensure!(approved_head == Some(sha), "fork requires approval for this head SHA")
            }
            Match::Run => {}
        }
        let payload = &event.payload;
        let rule = &self.pull_request;
        let patch = self.needs_diff().then(diff).transpose()?.map(Value::String);
        let mut inputs = Map::new();
        for (name, path) in &rule.inputs {
            let value = if path == "git.diff" {
                patch.as_ref()
            } else {
                lookup(payload, path)
            }
            .filter(|value| scalar(value))
            .with_context(|| format!("missing or non-scalar event input at {path}"))?;
            inputs.insert(name.clone(), value.clone());
        }
        Ok(Some(Value::Object(inputs)))
    }
}

#[cfg(test)]
mod tests;
