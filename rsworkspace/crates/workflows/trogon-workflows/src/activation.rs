use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use async_nats::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub source: String,
    pub id: String,
    pub payload: Value,
    pub approval: Option<Approval>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub revision: String,
    pub subject: String,
}

impl Event {
    pub(crate) fn validate(&self) -> Result<()> {
        validate_source(&self.source)?;
        ensure!(valid_text(&self.id), "invalid delivery ID");
        if let Some(approval) = &self.approval {
            ensure!(
                valid_text(&approval.subject) && valid_text(&approval.revision),
                "invalid approval subject or revision"
            );
        }
        Ok(())
    }
}

pub trait Connector {
    /// Stable, non-secret configuration included in the run fingerprint.
    fn identity(&self) -> Value;
    /// Only protocols that support offloaded payloads may request object reads.
    fn supports_claim_checks(&self) -> bool {
        true
    }
    /// Validate the supplied bytes locally. Errors are permanent delivery rejections.
    /// Defer external lookups to `resolve`.
    fn decode(&self, id: &str, headers: &HeaderMap, body: &[u8]) -> Result<Option<Event>>;
    /// Return a [`ContextRejected`] error when no retry can supply the requested context.
    fn resolve(&self, event: &Event, key: &str) -> Result<Value>;
}

/// A permanent failure to supply required event context.
#[derive(Debug)]
pub struct ContextRejected(pub &'static str);

impl std::fmt::Display for ContextRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

/// Reads already normalized events from an authenticated producer.
pub struct Envelope;

impl Connector for Envelope {
    fn identity(&self) -> Value {
        Value::String("envelope".into())
    }

    fn decode(&self, id: &str, _headers: &HeaderMap, body: &[u8]) -> Result<Option<Event>> {
        let event: Event = serde_json::from_slice(body)?;
        event.validate()?;
        ensure!(event.id == id, "envelope delivery ID mismatch");
        Ok(Some(event))
    }

    fn resolve(&self, _event: &Event, _key: &str) -> Result<Value> {
        bail!("event envelopes cannot resolve external context")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct On {
    source: String,
    #[serde(default, deserialize_with = "crate::mapping::unique_map")]
    filters: BTreeMap<String, Value>,
    #[serde(default, deserialize_with = "crate::mapping::unique_map")]
    inputs: BTreeMap<String, String>,
    #[serde(default, deserialize_with = "crate::mapping::unique_map")]
    context: BTreeMap<String, String>,
}

fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains(char::is_control)
}

fn validate_source(source: &str) -> Result<()> {
    ensure!(
        valid_text(source) && source.trim() == source && source != "manual",
        "invalid or reserved event source"
    );
    Ok(())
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

impl On {
    pub fn input_names(&self) -> impl Iterator<Item = &str> {
        self.inputs.keys().chain(self.context.keys()).map(String::as_str)
    }

    pub fn validate(&self) -> Result<()> {
        validate_source(&self.source)?;
        for (path, value) in &self.filters {
            let valid = match value {
                Value::Array(options) => !options.is_empty() && options.iter().all(scalar),
                single => scalar(single),
            };
            ensure!(path.split('.').all(identifier) && valid, "invalid event filter");
        }
        ensure!(self.input_names().all(identifier), "invalid input name");
        ensure!(
            self.inputs.values().all(|path| path.split('.').all(identifier)),
            "invalid event input path"
        );
        for (name, key) in &self.context {
            ensure!(
                !self.inputs.contains_key(name),
                "duplicate event and context input {name}"
            );
            ensure!(valid_text(key), "empty or invalid context key");
        }
        Ok(())
    }

    pub fn matches(&self, event: &Event) -> Result<bool> {
        self.validate()?;
        event.validate()?;
        Ok(event.source == self.source
            && self.filters.iter().all(|(path, expected)| {
                lookup(&event.payload, path).is_some_and(|actual| match expected {
                    Value::Array(options) => options.contains(actual),
                    single => single == actual,
                })
            }))
    }

    /// Resolve context only after the caller has checked approval and replay.
    pub fn inputs(&self, event: &Event, connector: &dyn Connector) -> Result<Value> {
        ensure!(self.matches(event)?, "event does not match the workflow");
        let mut inputs = Map::new();
        for (name, path) in &self.inputs {
            let value = lookup(&event.payload, path)
                .filter(|value| scalar(value))
                .context(ContextRejected("invalid event input"))
                .with_context(|| format!("missing or non-scalar event input at {path}"))?;
            inputs.insert(name.clone(), value.clone());
        }
        let mut resolved = BTreeMap::new();
        for (name, key) in &self.context {
            let value = match resolved.entry(key) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let value = connector.resolve(event, key)?;
                    ensure!(
                        scalar(&value),
                        anyhow::Error::msg(ContextRejected("invalid context input"))
                            .context(format!("expected scalar context input {name}"))
                    );
                    entry.insert(value)
                }
            };
            inputs.insert(name.clone(), value.clone());
        }
        Ok(Value::Object(inputs))
    }
}

#[cfg(test)]
mod tests;
