//! Schedule client: create, get, and delete cron-based durable schedules.
//!
//! Schedules tell the server to create a fresh promise on a cron cadence.
//! Each tick the server creates `promise_id_template` (with the tick timestamp
//! interpolated), runs it through the normal task/execute flow, and routes it
//! to any registered worker that matches `workflow:target`.

use std::collections::HashMap;
use std::sync::Arc;

use crate::error::{ClientError, Result};
use crate::network::Transport;
use crate::wire::{Tags, Value};

// ─── Wire request shapes ──────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize)]
struct ScheduleCreateData {
    id: String,
    cron: String,
    #[serde(rename = "promiseId")]
    promise_id: String,
    #[serde(rename = "promiseTimeout")]
    promise_timeout: i64,
    #[serde(rename = "promiseParam")]
    promise_param: Value,
    #[serde(rename = "promiseTags")]
    promise_tags: Tags,
}

#[derive(Debug, Clone, serde::Serialize)]
struct ScheduleGetData {
    id: String,
}

#[derive(Debug, Clone, serde::Serialize)]
struct ScheduleDeleteData {
    id: String,
}

// ─── Schedule domain type ─────────────────────────────────────────────────────

/// A durable schedule returned by the server.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Schedule {
    pub id: String,
    pub cron: String,
    #[serde(rename = "promiseId")]
    pub promise_id: String,
    #[serde(rename = "promiseTimeout")]
    pub promise_timeout: i64,
    #[serde(rename = "promiseParam")]
    pub promise_param: Value,
    #[serde(rename = "promiseTags")]
    pub promise_tags: HashMap<String, String>,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    #[serde(rename = "nextRunAt")]
    pub next_run_at: i64,
    #[serde(rename = "lastRunAt", skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
}

fn extract_schedule(data: serde_json::Value) -> Result<Schedule> {
    let inner = data
        .get("schedule")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("server response missing 'schedule' field: {data}"))?;
    serde_json::from_value(inner).map_err(ClientError::MalformedReply)
}

// ─── Options ──────────────────────────────────────────────────────────────────

/// Options for creating a schedule.
pub struct ScheduleCreateOptions {
    pub id: String,
    pub cron: String,
    /// Template for created promise IDs. The server may interpolate `{ts}` with
    /// the Unix-ms timestamp of the tick.
    pub promise_id: String,
    pub promise_timeout: i64,
    pub promise_param: Value,
    pub promise_tags: Tags,
}

impl ScheduleCreateOptions {
    pub fn new(
        id: impl Into<String>,
        cron: impl Into<String>,
        promise_id: impl Into<String>,
        promise_timeout: i64,
    ) -> Self {
        Self {
            id: id.into(),
            cron: cron.into(),
            promise_id: promise_id.into(),
            promise_timeout,
            promise_param: Value::default(),
            promise_tags: Tags::default(),
        }
    }

    pub fn promise_param(mut self, param: Value) -> Self {
        self.promise_param = param;
        self
    }

    pub fn promise_tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.promise_tags.0.insert(key.into(), value.into());
        self
    }
}

// ─── ScheduleClient ───────────────────────────────────────────────────────────

/// Sub-client for schedule operations.
#[derive(Clone)]
pub struct ScheduleClient {
    transport: Arc<Transport>,
}

impl ScheduleClient {
    pub fn new(transport: Arc<Transport>) -> Self {
        Self { transport }
    }

    /// Create a new cron schedule (idempotent).
    pub async fn create(&self, opts: ScheduleCreateOptions) -> Result<Schedule> {
        #[cfg(feature = "payload-protection")]
        if self.transport.codec().is_protected() {
            return Err(ClientError::UnsupportedEnvelope {
                reason: "schedule_binding_unsupported".to_owned(),
                alias: None,
                origin: self.transport.origin().to_owned(),
                field: Some("value".to_owned()),
                promise_id: None,
            });
        }
        let data = ScheduleCreateData {
            id: opts.id,
            cron: opts.cron,
            promise_id: opts.promise_id,
            promise_timeout: opts.promise_timeout,
            promise_param: opts.promise_param,
            promise_tags: opts.promise_tags,
        };
        let resp = self.transport.send("schedule.create", &data).await?;
        extract_schedule(resp.data)
    }

    /// Get a schedule by ID.
    pub async fn get(&self, id: &str) -> Result<Schedule> {
        let data = ScheduleGetData { id: id.to_owned() };
        let resp = self.transport.send("schedule.get", &data).await?;
        extract_schedule(resp.data)
    }

    /// Delete a schedule by ID.
    ///
    /// Returns `Ok(())` on success (204-equivalent) or a server error.
    pub async fn delete(&self, id: &str) -> Result<()> {
        let data = ScheduleDeleteData { id: id.to_owned() };
        self.transport.send("schedule.delete", &data).await?;
        Ok(())
    }
}
