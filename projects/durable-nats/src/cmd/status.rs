//! Read-only operational status for one retained workflow origin.

use std::collections::HashMap;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use clap::Args as ClapArgs;
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use durable_nats::constants::{is_reserved_key, KV_BUCKET};
use durable_nats::journal::{MARKER_INFLIGHT, TAG_MARKER};
use durable_nats::store::OriginState;

#[derive(ClapArgs, Debug)]
#[command(about = "Inspect read-only readiness and origin progress status")]
pub struct Args {
    /// NATS server URL
    #[arg(long, default_value = "nats://127.0.0.1:4222")]
    pub nats_url: String,

    /// Origin whose retained state should be inspected
    #[arg(long, conflicts_with = "all", required_unless_present = "all")]
    pub origin: Option<String>,

    /// Inspect a bounded aggregate of all retained origin states
    #[arg(long, conflicts_with = "origin")]
    pub all: bool,

    /// Emit JSON instead of a table
    #[arg(long)]
    pub json: bool,

    /// Compare an aggregate scan with a prior status inventory token
    #[arg(long)]
    pub inventory_token: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub ready: bool,
    pub origin: String,
    pub revision: u64,
    pub observed_at: i64,
    pub state_bytes: usize,
    pub pending_promises: usize,
    pub overdue_promises: usize,
    pub pending_tasks: usize,
    pub acquired_tasks: usize,
    pub overdue_tasks: usize,
    pub queued_messages: usize,
    pub queued_timeouts: usize,
    pub pending_unknown_effects: usize,
    pub oldest_pending_age_ms: Option<i64>,
    pub oldest_runnable_age_ms: Option<i64>,
    pub oldest_acquired_age_ms: Option<i64>,
    pub oldest_task_age_ms: Option<i64>,
    pub inventory_revision: u64,
    pub inventory_uncertain: bool,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AggregateReport {
    pub ready: bool,
    pub observed_at: i64,
    pub origin_count: usize,
    pub truncated: bool,
    pub corrupt_origins: usize,
    pub pending_promises: usize,
    pub overdue_promises: usize,
    pub pending_tasks: usize,
    pub acquired_tasks: usize,
    pub overdue_tasks: usize,
    pub queued_messages: usize,
    pub queued_timeouts: usize,
    pub pending_unknown_effects: usize,
    pub max_state_bytes: usize,
    pub oldest_pending_age_ms: Option<i64>,
    pub oldest_runnable_age_ms: Option<i64>,
    pub oldest_acquired_age_ms: Option<i64>,
    pub oldest_task_age_ms: Option<i64>,
    pub inventory_revision: u64,
    pub inventory_uncertain: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory_token: Option<String>,
    pub inventory_count: usize,
    pub inventory_complete: bool,
    pub consumers: ConsumerStatus,
}

const INVENTORY_TOKEN_PAGE_SIZE: usize = 128;
const INVENTORY_TOKEN_TTL_MS: i64 = 5 * 60 * 1_000;

#[derive(Debug, Deserialize)]
struct StatusInventoryToken {
    version: u8,
    bucket: String,
    reader: String,
    filter: String,
    #[serde(rename = "pageSize")]
    page_size: usize,
    revision: u64,
    #[serde(rename = "keyCount")]
    key_count: usize,
    #[serde(rename = "keyDigest")]
    key_digest: String,
    truncated: bool,
    #[serde(rename = "inventoryUncertain")]
    inventory_uncertain: bool,
    #[serde(rename = "expiresAt")]
    expires_at: i64,
}

#[derive(Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConsumerStatus {
    pub count: usize,
    pub ack_pending: usize,
    pub pending: u64,
    pub redelivered: usize,
    pub max_ack_pending: i64,
    pub max_deliver: i64,
    /// Sum of the finite per-consumer acknowledgement limits.
    pub ack_capacity: u64,
    /// True when at least one consumer reports an unlimited or unknown limit.
    pub ack_capacity_unknown: bool,
    /// True when a finite acknowledgement limit is currently full.
    pub ack_saturated: bool,
}

fn record_consumer(status: &mut ConsumerStatus, info: &async_nats::jetstream::consumer::Info) {
    record_consumer_metrics(
        status,
        info.num_ack_pending,
        info.num_pending,
        info.num_redelivered,
        info.config.max_ack_pending,
        info.config.max_deliver,
    );
}

fn record_consumer_metrics(
    status: &mut ConsumerStatus,
    ack_pending: usize,
    pending: u64,
    redelivered: usize,
    max_ack_pending: i64,
    max_deliver: i64,
) {
    status.count += 1;
    status.ack_pending = status.ack_pending.saturating_add(ack_pending);
    status.pending = status.pending.saturating_add(pending);
    status.redelivered = status.redelivered.saturating_add(redelivered);
    status.max_ack_pending = status.max_ack_pending.max(max_ack_pending);
    status.max_deliver = status.max_deliver.max(max_deliver);
    match u64::try_from(max_ack_pending) {
        Ok(limit) if limit > 0 => {
            status.ack_capacity = status.ack_capacity.saturating_add(limit);
            status.ack_saturated |= (ack_pending as u64) >= limit;
        }
        _ => status.ack_capacity_unknown = true,
    }
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    if args.all {
        return match collect_aggregate(&args).await {
            Ok(report) => {
                if args.json {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                } else {
                    print_aggregate_table(&report);
                }
                Ok(())
            }
            Err(error) => print_error(&args, error),
        };
    }

    let origin = args.origin.clone().unwrap_or_default();
    if origin.is_empty() {
        let error = anyhow::anyhow!("origin must not be empty");
        return print_error(&args, error);
    }
    match collect_report(&args).await {
        Ok(report) => {
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_table(&report);
            }
            Ok(())
        }
        Err(error) => print_error(&args, error),
    }
}

fn print_error(args: &Args, error: anyhow::Error) -> anyhow::Result<()> {
    if args.json {
        println!(
            "{}",
            serde_json::json!({
                "ready": false,
                "origin": args.origin.clone().unwrap_or_default(),
                "all": args.all,
                "error": error.to_string(),
            })
        );
    }
    Err(error)
}

fn inventory_digest(keys: &[String]) -> String {
    let mut hasher = Sha256::new();
    for key in keys {
        hasher.update(key.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

fn encode_inventory_token(
    revision: u64,
    keys: &[String],
    truncated: bool,
    inventory_uncertain: bool,
    expires_at: i64,
) -> String {
    let token = serde_json::json!({
        "version": 1,
        "bucket": KV_BUCKET,
        "reader": "status",
        "filter": "non-reserved-origin-keys",
        "pageSize": INVENTORY_TOKEN_PAGE_SIZE,
        "revision": revision,
        "keyCount": keys.len(),
        "keyDigest": inventory_digest(keys),
        "truncated": truncated,
        "inventoryUncertain": inventory_uncertain,
        "expiresAt": expires_at,
    });
    URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&token).expect("status inventory token is serializable"))
}

fn decode_inventory_token(raw: &str, now: i64) -> anyhow::Result<StatusInventoryToken> {
    let bytes = URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| anyhow::anyhow!("inventory token is not valid base64"))?;
    let token: StatusInventoryToken = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("inventory token is not valid JSON"))?;
    anyhow::ensure!(token.version == 1, "unsupported inventory token version");
    anyhow::ensure!(token.bucket == KV_BUCKET, "inventory token bucket mismatch");
    anyhow::ensure!(token.reader == "status", "inventory token reader mismatch");
    anyhow::ensure!(
        token.filter == "non-reserved-origin-keys",
        "inventory token filter mismatch"
    );
    anyhow::ensure!(
        token.page_size == INVENTORY_TOKEN_PAGE_SIZE,
        "inventory token page size mismatch"
    );
    anyhow::ensure!(token.expires_at >= now, "inventory token expired");
    Ok(token)
}

async fn collect_report(args: &Args) -> anyhow::Result<Report> {
    let nc = async_nats::connect(&args.nats_url)
        .await
        .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    durable_nats::server::validate_broker_version(&nc)?;
    let js = async_nats::jetstream::new(nc);
    let kv = js
        .get_key_value(KV_BUCKET)
        .await
        .map_err(|e| anyhow::anyhow!("read {KV_BUCKET}: {e}"))?;
    let origin = args.origin.as_deref().unwrap_or_default();
    let (state, revision) = durable_nats::store::load_state_direct(&kv, origin)
        .await
        .map_err(|e| anyhow::anyhow!("read origin state: {e}"))?
        .ok_or_else(|| anyhow::anyhow!("origin state not found"))?;
    report_at(&state, revision, chrono::Utc::now().timestamp_millis())
}

async fn collect_aggregate(args: &Args) -> anyhow::Result<AggregateReport> {
    const MAX_ORIGINS: usize = 128;
    let nc = async_nats::connect(&args.nats_url)
        .await
        .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    durable_nats::server::validate_broker_version(&nc)?;
    let js = async_nats::jetstream::new(nc);
    let kv = js
        .get_key_value(KV_BUCKET)
        .await
        .map_err(|e| anyhow::anyhow!("read {KV_BUCKET}: {e}"))?;
    let stream = js
        .get_stream(durable_nats::constants::STREAM_NAME)
        .await
        .map_err(|e| anyhow::anyhow!("read workflow stream: {e}"))?;
    let mut consumers = stream.consumers();
    let mut consumer_status = ConsumerStatus::default();
    while let Some(info) = consumers
        .try_next()
        .await
        .map_err(|e| anyhow::anyhow!("read workflow consumers: {e}"))?
    {
        record_consumer(&mut consumer_status, &info);
    }
    let mut kv = kv;
    let inventory_start = kv
        .stream
        .info()
        .await
        .map_err(|e| anyhow::anyhow!("read {KV_BUCKET} inventory: {e}"))?
        .state
        .last_sequence;
    let mut keys = kv
        .keys()
        .await
        .map_err(|e| anyhow::anyhow!("list {KV_BUCKET}: {e}"))?;
    let now = chrono::Utc::now().timestamp_millis();
    let previous_token = args
        .inventory_token
        .as_deref()
        .map(|raw| decode_inventory_token(raw, now))
        .transpose()?;
    let mut reports = Vec::new();
    let mut inventory_keys = Vec::new();
    let mut corrupt_origins = 0;
    let mut truncated = false;
    while let Some(key) = keys.next().await {
        let key = match key {
            Ok(key) => key,
            Err(_) => {
                corrupt_origins += 1;
                continue;
            }
        };
        if is_reserved_key(&key) {
            continue;
        }
        if inventory_keys.len() >= MAX_ORIGINS {
            truncated = true;
            break;
        }
        inventory_keys.push(key.clone());
        match durable_nats::store::load_state_at_key(&kv, &key).await {
            Ok(Some((state, revision))) => match report_at(&state, revision, now) {
                Ok(report) => reports.push(report),
                Err(_) => corrupt_origins += 1,
            },
            Ok(None) | Err(_) => corrupt_origins += 1,
        }
    }
    let inventory_revision = kv
        .stream
        .info()
        .await
        .map_err(|e| anyhow::anyhow!("read {KV_BUCKET} inventory: {e}"))?
        .state
        .last_sequence;
    inventory_keys.sort();
    let inventory_uncertain = inventory_revision != inventory_start;
    let inventory_complete = corrupt_origins == 0 && !truncated && !inventory_uncertain;
    let mut report = aggregate_reports_with_inventory(
        &reports,
        corrupt_origins,
        truncated,
        now,
        inventory_revision,
        inventory_uncertain,
        consumer_status,
    );
    report.inventory_token = Some(encode_inventory_token(
        inventory_start,
        &inventory_keys,
        truncated,
        inventory_uncertain,
        now.saturating_add(INVENTORY_TOKEN_TTL_MS),
    ));
    report.inventory_count = inventory_keys.len();
    report.inventory_complete = inventory_complete;
    if let Some(previous) = previous_token {
        let current_digest = inventory_digest(&inventory_keys);
        if previous.revision != inventory_start
            || previous.key_count != inventory_keys.len()
            || previous.key_digest != current_digest
            || previous.truncated != truncated
            || previous.inventory_uncertain != inventory_uncertain
        {
            report.inventory_uncertain = true;
            report.inventory_complete = false;
            report.ready = false;
        }
    }
    Ok(report)
}

#[cfg(test)]
pub fn aggregate_reports(
    reports: &[Report],
    corrupt_origins: usize,
    truncated: bool,
    observed_at: i64,
) -> AggregateReport {
    aggregate_reports_with_inventory(
        reports,
        corrupt_origins,
        truncated,
        observed_at,
        0,
        false,
        ConsumerStatus::default(),
    )
}

fn aggregate_reports_with_inventory(
    reports: &[Report],
    corrupt_origins: usize,
    truncated: bool,
    observed_at: i64,
    inventory_revision: u64,
    inventory_uncertain: bool,
    consumers: ConsumerStatus,
) -> AggregateReport {
    AggregateReport {
        ready: corrupt_origins == 0 && !truncated && !inventory_uncertain,
        observed_at,
        origin_count: reports.len(),
        truncated,
        corrupt_origins,
        pending_promises: reports.iter().map(|r| r.pending_promises).sum(),
        overdue_promises: reports.iter().map(|r| r.overdue_promises).sum(),
        pending_tasks: reports.iter().map(|r| r.pending_tasks).sum(),
        acquired_tasks: reports.iter().map(|r| r.acquired_tasks).sum(),
        overdue_tasks: reports.iter().map(|r| r.overdue_tasks).sum(),
        queued_messages: reports.iter().map(|r| r.queued_messages).sum(),
        queued_timeouts: reports.iter().map(|r| r.queued_timeouts).sum(),
        pending_unknown_effects: reports.iter().map(|r| r.pending_unknown_effects).sum(),
        max_state_bytes: reports.iter().map(|r| r.state_bytes).max().unwrap_or(0),
        oldest_pending_age_ms: reports.iter().filter_map(|r| r.oldest_pending_age_ms).max(),
        oldest_runnable_age_ms: reports
            .iter()
            .filter_map(|r| r.oldest_runnable_age_ms)
            .max(),
        oldest_acquired_age_ms: reports
            .iter()
            .filter_map(|r| r.oldest_acquired_age_ms)
            .max(),
        oldest_task_age_ms: reports.iter().filter_map(|r| r.oldest_task_age_ms).max(),
        inventory_revision,
        inventory_uncertain,
        inventory_token: None,
        inventory_count: reports.len(),
        inventory_complete: corrupt_origins == 0 && !truncated && !inventory_uncertain,
        consumers,
    }
}

pub fn report_at(state: &OriginState, revision: u64, now: i64) -> anyhow::Result<Report> {
    let state_bytes = serde_json::to_vec(state)?.len();
    let pending_promises = state.promises.values().filter(|p| p.is_pending()).count();
    let overdue_promises = state
        .promises
        .values()
        .filter(|p| p.is_pending() && p.timeout_at <= now)
        .count();
    let pending_tasks = state
        .tasks
        .values()
        .filter(|task| task.state == "pending")
        .count();
    let acquired_tasks = state
        .tasks
        .values()
        .filter(|task| task.state == "acquired")
        .count();
    let overdue_tasks = state
        .tasks
        .values()
        .filter(|task| {
            matches!(task.state.as_str(), "pending" | "acquired")
                && task.timeout_at.is_some_and(|deadline| deadline <= now)
        })
        .count();
    let pending_unknown_effects = state
        .promises
        .values()
        .filter(|promise| {
            promise.is_pending()
                && promise
                    .tags
                    .get(TAG_MARKER)
                    .is_some_and(|marker| marker == MARKER_INFLIGHT)
        })
        .count();
    let oldest_pending_age_ms = state
        .promises
        .values()
        .filter(|promise| promise.is_pending())
        .map(|promise| now.saturating_sub(promise.created_at).max(0))
        .max();
    let oldest_task_age_ms = state
        .tasks
        .values()
        .filter(|task| matches!(task.state.as_str(), "pending" | "acquired"))
        .filter_map(|task| state.promises.get(&task.id))
        .map(|promise| now.saturating_sub(promise.created_at).max(0))
        .max();
    let oldest_runnable_age_ms = state
        .tasks
        .values()
        .filter(|task| task.state == "pending")
        .filter_map(|task| state.promises.get(&task.id))
        .map(|promise| now.saturating_sub(promise.created_at).max(0))
        .max();
    let oldest_acquired_age_ms = state
        .tasks
        .values()
        .filter(|task| task.state == "acquired")
        .filter_map(|task| state.promises.get(&task.id))
        .map(|promise| now.saturating_sub(promise.created_at).max(0))
        .max();

    Ok(Report {
        ready: true,
        origin: state.origin.clone(),
        revision,
        observed_at: now,
        state_bytes,
        pending_promises,
        overdue_promises,
        pending_tasks,
        acquired_tasks,
        overdue_tasks,
        queued_messages: state.messages.len(),
        queued_timeouts: state.timeouts.len(),
        pending_unknown_effects,
        oldest_pending_age_ms,
        oldest_runnable_age_ms,
        oldest_acquired_age_ms,
        oldest_task_age_ms,
        inventory_revision: revision,
        inventory_uncertain: false,
    })
}

fn print_table(report: &Report) {
    let fields: HashMap<&str, String> = [
        ("ready", report.ready.to_string()),
        ("origin", report.origin.clone()),
        ("revision", report.revision.to_string()),
        ("observedAt", report.observed_at.to_string()),
        ("stateBytes", report.state_bytes.to_string()),
        ("pendingPromises", report.pending_promises.to_string()),
        ("overduePromises", report.overdue_promises.to_string()),
        ("pendingTasks", report.pending_tasks.to_string()),
        ("acquiredTasks", report.acquired_tasks.to_string()),
        ("overdueTasks", report.overdue_tasks.to_string()),
        ("queuedMessages", report.queued_messages.to_string()),
        ("queuedTimeouts", report.queued_timeouts.to_string()),
        (
            "pendingUnknownEffects",
            report.pending_unknown_effects.to_string(),
        ),
        (
            "oldestPendingAgeMs",
            report
                .oldest_pending_age_ms
                .map_or_else(|| "none".to_owned(), |age| age.to_string()),
        ),
        (
            "oldestRunnableAgeMs",
            report
                .oldest_runnable_age_ms
                .map_or_else(|| "none".to_owned(), |age| age.to_string()),
        ),
        (
            "oldestAcquiredAgeMs",
            report
                .oldest_acquired_age_ms
                .map_or_else(|| "none".to_owned(), |age| age.to_string()),
        ),
        (
            "oldestTaskAgeMs",
            report
                .oldest_task_age_ms
                .map_or_else(|| "none".to_owned(), |age| age.to_string()),
        ),
        ("inventoryRevision", report.inventory_revision.to_string()),
        ("inventoryUncertain", report.inventory_uncertain.to_string()),
    ]
    .into_iter()
    .collect();
    for key in [
        "ready",
        "origin",
        "revision",
        "observedAt",
        "stateBytes",
        "pendingPromises",
        "overduePromises",
        "pendingTasks",
        "acquiredTasks",
        "overdueTasks",
        "queuedMessages",
        "queuedTimeouts",
        "pendingUnknownEffects",
        "oldestPendingAgeMs",
        "oldestRunnableAgeMs",
        "oldestAcquiredAgeMs",
        "oldestTaskAgeMs",
        "inventoryRevision",
        "inventoryUncertain",
    ] {
        println!("{key}\t{}", fields[key]);
    }
}

fn print_aggregate_table(report: &AggregateReport) {
    println!("ready\t{}", report.ready);
    println!("observedAt\t{}", report.observed_at);
    println!("originCount\t{}", report.origin_count);
    println!("truncated\t{}", report.truncated);
    println!("corruptOrigins\t{}", report.corrupt_origins);
    println!("pendingPromises\t{}", report.pending_promises);
    println!("overduePromises\t{}", report.overdue_promises);
    println!("pendingTasks\t{}", report.pending_tasks);
    println!("acquiredTasks\t{}", report.acquired_tasks);
    println!("overdueTasks\t{}", report.overdue_tasks);
    println!("queuedMessages\t{}", report.queued_messages);
    println!("queuedTimeouts\t{}", report.queued_timeouts);
    println!("pendingUnknownEffects\t{}", report.pending_unknown_effects);
    println!(
        "oldestPendingAgeMs\t{}",
        report
            .oldest_pending_age_ms
            .map_or_else(|| "none".to_owned(), |age| age.to_string())
    );
    println!(
        "oldestRunnableAgeMs\t{}",
        report
            .oldest_runnable_age_ms
            .map_or_else(|| "none".to_owned(), |age| age.to_string())
    );
    println!(
        "oldestAcquiredAgeMs\t{}",
        report
            .oldest_acquired_age_ms
            .map_or_else(|| "none".to_owned(), |age| age.to_string())
    );
    println!(
        "oldestTaskAgeMs\t{}",
        report
            .oldest_task_age_ms
            .map_or_else(|| "none".to_owned(), |age| age.to_string())
    );
    println!("inventoryRevision\t{}", report.inventory_revision);
    println!("inventoryUncertain\t{}", report.inventory_uncertain);
    println!(
        "inventoryToken\t{}",
        report.inventory_token.as_deref().unwrap_or("none")
    );
    println!("inventoryCount\t{}", report.inventory_count);
    println!("inventoryComplete\t{}", report.inventory_complete);
    println!("maxStateBytes\t{}", report.max_state_bytes);
    println!("consumerCount\t{}", report.consumers.count);
    println!("consumerAckPending\t{}", report.consumers.ack_pending);
    println!("consumerPending\t{}", report.consumers.pending);
    println!("consumerRedelivered\t{}", report.consumers.redelivered);
    println!(
        "consumerMaxAckPending\t{}",
        report.consumers.max_ack_pending
    );
    println!("consumerMaxDeliver\t{}", report.consumers.max_deliver);
    println!("consumerAckCapacity\t{}", report.consumers.ack_capacity);
    println!(
        "consumerAckCapacityUnknown\t{}",
        report.consumers.ack_capacity_unknown
    );
    println!("consumerAckSaturated\t{}", report.consumers.ack_saturated);
}

#[cfg(test)]
mod tests {
    use super::*;
    use durable_nats::protocol::Value;
    use durable_nats::store::{StoredPromise, StoredTask};

    #[test]
    fn reports_progress_and_unknown_effects_without_mutating_state() {
        let mut state = OriginState::new("status-origin");
        state.promises.insert(
            "pending".to_owned(),
            StoredPromise {
                id: "pending".to_owned(),
                state: "pending".to_owned(),
                param: Value::default(),
                value: Value::default(),
                tags: HashMap::new(),
                timeout_at: 90,
                created_at: 80,
                settled_at: None,
                settlement_seq: None,
            },
        );
        state.promises.insert(
            "task".to_owned(),
            StoredPromise {
                id: "task".to_owned(),
                state: "pending".to_owned(),
                param: Value::default(),
                value: Value::default(),
                tags: HashMap::new(),
                timeout_at: 1_000,
                created_at: 1,
                settled_at: None,
                settlement_seq: None,
            },
        );
        state.promises.insert(
            "unknown".to_owned(),
            StoredPromise {
                id: "unknown".to_owned(),
                state: "pending".to_owned(),
                param: Value::default(),
                value: Value::default(),
                tags: HashMap::from([(TAG_MARKER.to_owned(), MARKER_INFLIGHT.to_owned())]),
                timeout_at: 1_000,
                created_at: 1,
                settled_at: None,
                settlement_seq: None,
            },
        );
        state.tasks.insert(
            "task".to_owned(),
            StoredTask {
                id: "task".to_owned(),
                state: "acquired".to_owned(),
                version: 1,
                resumes: Vec::new(),
                ttl: Some(100),
                pid: Some("worker".to_owned()),
                timeout_at: Some(90),
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
                parked: None,
            },
        );
        state.tasks.insert(
            "pending".to_owned(),
            StoredTask {
                id: "pending".to_owned(),
                state: "pending".to_owned(),
                version: 2,
                resumes: Vec::new(),
                ttl: None,
                pid: None,
                timeout_at: None,
                attempt: None,
                attempt_ended: false,
                attempt_count: None,
                policy_id: None,
                failure_class: None,
                next_retry_at: None,
                parked: None,
            },
        );
        let report = report_at(&state, 7, 100).unwrap();
        assert!(report.ready);
        assert_eq!(report.revision, 7);
        assert_eq!(report.pending_promises, 3);
        assert_eq!(report.overdue_promises, 1);
        assert_eq!(report.acquired_tasks, 1);
        assert_eq!(report.overdue_tasks, 1);
        assert_eq!(report.pending_unknown_effects, 1);
        assert_eq!(report.oldest_pending_age_ms, Some(99));
        assert_eq!(report.oldest_runnable_age_ms, Some(20));
        assert_eq!(report.oldest_acquired_age_ms, Some(99));
        assert_eq!(report.oldest_task_age_ms, Some(99));
        assert_eq!(report.inventory_revision, 7);
        assert!(!report.inventory_uncertain);
        assert!(state.messages.is_empty());
    }

    #[test]
    fn aggregates_bounded_origin_reports_and_marks_corruption() {
        let state = OriginState::new("aggregate-origin");
        let report = report_at(&state, 3, 100).unwrap();
        let aggregate = aggregate_reports(&[report], 1, true, 100);
        assert!(!aggregate.ready);
        assert_eq!(aggregate.origin_count, 1);
        assert!(aggregate.truncated);
        assert_eq!(aggregate.corrupt_origins, 1);
        assert!(aggregate.max_state_bytes > 0);
        assert_eq!(aggregate.oldest_pending_age_ms, None);
        assert_eq!(aggregate.oldest_runnable_age_ms, None);
        assert_eq!(aggregate.oldest_acquired_age_ms, None);
        assert_eq!(aggregate.oldest_task_age_ms, None);
        assert_eq!(aggregate.inventory_revision, 0);
        assert!(!aggregate.inventory_uncertain);
    }

    #[test]
    fn incomplete_bounded_scan_is_not_ready() {
        let state = OriginState::new("truncated-origin");
        let report = report_at(&state, 4, 100).unwrap();
        let aggregate = aggregate_reports(&[report], 0, true, 100);

        assert!(!aggregate.ready);
        assert!(aggregate.truncated);
        assert_eq!(aggregate.corrupt_origins, 0);
    }

    #[test]
    fn changing_inventory_is_not_ready() {
        let state = OriginState::new("changing-origin");
        let report = report_at(&state, 5, 100).unwrap();
        let aggregate = aggregate_reports_with_inventory(
            &[report],
            0,
            false,
            100,
            12,
            true,
            ConsumerStatus::default(),
        );

        assert!(!aggregate.ready);
        assert_eq!(aggregate.inventory_revision, 12);
        assert!(aggregate.inventory_uncertain);
    }

    #[test]
    fn inventory_token_binds_revision_and_key_digest() {
        let keys = vec!["origin-a".to_owned(), "origin-b".to_owned()];
        let token = encode_inventory_token(12, &keys, false, false, 500);
        let decoded: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(token).expect("token decodes"))
                .expect("token JSON");
        assert_eq!(decoded["bucket"], KV_BUCKET);
        assert_eq!(decoded["revision"], 12);
        assert_eq!(decoded["keyCount"], 2);
        assert_eq!(decoded["truncated"], false);
        assert_eq!(decoded["inventoryUncertain"], false);
    }

    #[test]
    fn inventory_token_can_be_reused_until_expiry() {
        let keys = vec!["origin-a".to_owned()];
        let token = encode_inventory_token(12, &keys, false, false, 500);
        let decoded = decode_inventory_token(&token, 500).unwrap();
        assert_eq!(decoded.revision, 12);
        assert!(decode_inventory_token(&token, 501).is_err());
    }

    #[test]
    fn consumer_status_exposes_capacity_and_saturation_without_guessing_unlimited() {
        let mut status = ConsumerStatus::default();
        record_consumer_metrics(&mut status, 2, 4, 1, 2, 5);
        record_consumer_metrics(&mut status, 1, 3, 0, -1, -1);

        assert_eq!(status.count, 2);
        assert_eq!(status.ack_pending, 3);
        assert_eq!(status.ack_capacity, 2);
        assert!(status.ack_capacity_unknown);
        assert!(status.ack_saturated);
    }
}
