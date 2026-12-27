use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};

pub use crate::constants::{DEBUG_KEY, KV_BUCKET, QUEUE_GROUP, STREAM_NAME, SUBJECT_PREFIX};

/// Creates or updates the request/timeout JetStream stream.
pub async fn ensure_stream(
    js: &async_nats::jetstream::Context,
    partitions: usize,
) -> anyhow::Result<()> {
    ensure_stream_with_replicas(js, partitions, None).await
}

fn check_replicas(name: &str, requested: Option<u8>, actual: usize) -> anyhow::Result<()> {
    if let Some(replicas) = requested {
        anyhow::ensure!(
            usize::from(replicas) == actual,
            "{name} replica count is {actual}, expected {replicas}. Change replication before starting the engine"
        );
    }
    Ok(())
}

/// An explicit replica count is a requirement, never an instruction to resize a live stream.
pub async fn ensure_stream_with_replicas(
    js: &async_nats::jetstream::Context,
    partitions: usize,
    replicas: Option<u8>,
) -> anyhow::Result<()> {
    validate_replicas(replicas)?;
    anyhow::ensure!(
        partitions > 0,
        "at least one workflow partition is required"
    );
    let transform_src = format!("{}.*", SUBJECT_PREFIX);
    // JetStream partition-transform macro syntax: {{partition(N,1)}} routes
    // each subject to one of N partitions using a hash of the first token.
    let transform_dest = format!("{}.{{{{partition({},1)}}}}", SUBJECT_PREFIX, partitions);

    let cfg = async_nats::jetstream::stream::Config {
        name: STREAM_NAME.to_owned(),
        num_replicas: usize::from(replicas.unwrap_or(1)),
        subjects: vec![transform_src.clone(), "workflow.timeouts.>".to_owned()],
        subject_transform: Some(async_nats::jetstream::stream::SubjectTransform {
            source: transform_src,
            destination: transform_dest,
        }),
        ..Default::default()
    };

    // The pinned client predates the scheduler flag. Round-trip the raw
    // config so enabling it also preserves server fields the client cannot see.
    let info: serde_json::Value = js
        .request(format!("STREAM.INFO.{STREAM_NAME}"), &())
        .await?;
    let mut config = match info.get("error") {
        Some(error) if error["err_code"].as_u64() == Some(10059) => serde_json::to_value(&cfg)?,
        Some(error) => anyhow::bail!("read workflow stream: {error}"),
        None => info
            .get("config")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("stream info omitted config"))?,
    };
    let existing = info.get("error").is_none();
    if existing {
        let live: async_nats::jetstream::stream::Config = serde_json::from_value(config.clone())?;
        check_replicas(STREAM_NAME, replicas, live.num_replicas)?;
        let mut live_subjects = live.subjects;
        let mut want_subjects = cfg.subjects.clone();
        live_subjects.sort();
        want_subjects.sort();
        if live_subjects != want_subjects || live.subject_transform != cfg.subject_transform {
            anyhow::bail!("workflow stream subjects or partition routing differ from the requested configuration");
        }
    }
    if existing && config["allow_msg_schedules"] == true && config["allow_direct"] == true {
        return Ok(());
    }
    config["allow_msg_schedules"] = true.into();
    config["allow_direct"] = true.into();
    let operation = if existing { "UPDATE" } else { "CREATE" };
    let response: serde_json::Value = js
        .request(format!("STREAM.{operation}.{STREAM_NAME}"), &config)
        .await?;
    if let Some(error) = response.get("error") {
        anyhow::bail!("enable workflow message scheduling: {error}");
    }
    anyhow::ensure!(
        response["config"]["allow_msg_schedules"].as_bool() == Some(true),
        "workflow stream requires message scheduling support; use NATS 2.14 or newer"
    );
    let live: async_nats::jetstream::stream::Config =
        serde_json::from_value(response["config"].clone())?;
    check_replicas(STREAM_NAME, replicas, live.num_replicas)
}

fn validate_replicas(replicas: Option<u8>) -> anyhow::Result<()> {
    anyhow::ensure!(
        replicas.is_none_or(|n| (1..=5).contains(&n)),
        "replicas must be between 1 and 5"
    );
    Ok(())
}

/// Creates one durable pull consumer per entry in `partitions`.
pub async fn subscribe(
    js: &async_nats::jetstream::Context,
    partitions: &[usize],
) -> anyhow::Result<Vec<async_nats::jetstream::consumer::PullConsumer>> {
    subscribe_with_max_deliver(js, partitions, None).await
}

/// Creates request consumers with an optional delivery cap.
///
/// A finite cap moves a persistently failing request to JetStream's
/// max-deliveries advisory instead of retrying it forever. The advisory is an
/// operator repair signal. It does not discard the request's durable intent.
pub async fn subscribe_with_max_deliver(
    js: &async_nats::jetstream::Context,
    partitions: &[usize],
    max_deliver: Option<i64>,
) -> anyhow::Result<Vec<async_nats::jetstream::consumer::PullConsumer>> {
    subscribe_with_limits(js, partitions, max_deliver, 1).await
}

pub(crate) async fn subscribe_with_limits(
    js: &async_nats::jetstream::Context,
    partitions: &[usize],
    max_deliver: Option<i64>,
    concurrency: u8,
) -> anyhow::Result<Vec<async_nats::jetstream::consumer::PullConsumer>> {
    anyhow::ensure!(
        (1..=64).contains(&concurrency),
        "partition concurrency must be between 1 and 64"
    );
    validate_max_deliver(max_deliver)?;
    let mut consumers = Vec::with_capacity(partitions.len());
    for &p in partitions {
        let subject = format!("{}.{}", SUBJECT_PREFIX, p);
        let name = format!("workflow-consumer-{}", p);

        let consumer = js
            .create_consumer_on_stream(
                async_nats::jetstream::consumer::pull::Config {
                    durable_name: Some(name),
                    filter_subject: subject,
                    ack_policy: async_nats::jetstream::consumer::AckPolicy::Explicit,
                    deliver_policy: async_nats::jetstream::consumer::DeliverPolicy::All,
                    // Leave room for delayed retries while other origins run.
                    // The limit applies across all engines sharing this durable.
                    max_ack_pending: i64::from(concurrency) * 2,
                    max_deliver: max_deliver.unwrap_or(-1),
                    ..Default::default()
                },
                STREAM_NAME,
            )
            .await
            .map_err(|e| anyhow::anyhow!("create consumer: {e}"))?;
        consumers.push(consumer);
    }
    Ok(consumers)
}

fn validate_max_deliver(max_deliver: Option<i64>) -> anyhow::Result<()> {
    anyhow::ensure!(
        max_deliver.is_none_or(|value| value > 0),
        "max_deliver must be positive when provided"
    );
    Ok(())
}

/// Returns the NATS request subject for an origin (base64-encoded token).
pub fn publish_subject(origin: &str) -> String {
    let token = if origin.len() <= 1024 {
        URL_SAFE_NO_PAD.encode(origin.as_bytes())
    } else {
        format!("h1={}", timeout_token(origin))
    };
    format!("{SUBJECT_PREFIX}.{token}")
}

/// Returns the nats:// address form used by outbox messages.
pub fn publish_address(origin: &str) -> String {
    format!("nats://{}", publish_subject(origin))
}

/// Returns the ordinary worker subject for a group. Groups longer than 1,024
/// UTF-8 bytes and groups starting with `w1=` use the digest form.
pub fn worker_subject(group: &str) -> String {
    use std::fmt::Write;

    if group.len() > 1024 || group.starts_with("w1=") {
        return format!("workers.w1={}", timeout_token(group));
    }
    let mut subject = String::from("workers.");
    for ch in group.chars() {
        if "%#/:<>?@[\\]^|*".contains(ch) || ch.is_ascii_control() || ch.is_whitespace() {
            for byte in ch.encode_utf8(&mut [0; 4]).as_bytes() {
                write!(subject, "%{byte:02X}").expect("writing to a String cannot fail");
            }
        } else {
            subject.push(ch);
        }
    }
    subject
}

/// Returns the subject a versioned worker serves for one function version.
pub fn versioned_worker_subject(group: &str, version: &str) -> String {
    format!("{}.{}", worker_subject(group), version)
}

/// Queue group a versioned worker uses for one function version.
pub fn versioned_queue_group(function: &str, version: &str) -> String {
    format!("{function}.{version}")
}

/// Returns or creates the WORKFLOW_STATE KV bucket.
pub async fn ensure_kv(
    js: &async_nats::jetstream::Context,
) -> anyhow::Result<async_nats::jetstream::kv::Store> {
    ensure_kv_with_replicas(js, None).await
}

/// Require the requested replication factor on the backing KV stream too.
pub async fn ensure_kv_with_replicas(
    js: &async_nats::jetstream::Context,
    replicas: Option<u8>,
) -> anyhow::Result<async_nats::jetstream::kv::Store> {
    validate_replicas(replicas)?;
    let store = match js.get_key_value(KV_BUCKET).await {
        Ok(store) => store,
        Err(error) => {
            // The client wraps missing buckets and permission failures alike.
            // Only create when the server actually reports stream not found.
            let info: serde_json::Value = js
                .request(format!("STREAM.INFO.KV_{KV_BUCKET}"), &())
                .await?;
            if info["error"]["err_code"].as_u64() == Some(10059) {
                js.create_key_value(async_nats::jetstream::kv::Config {
                    bucket: KV_BUCKET.to_owned(),
                    num_replicas: usize::from(replicas.unwrap_or(1)),
                    ..Default::default()
                })
                .await?
            } else if info.get("config").is_some() {
                // A peer may have completed bootstrap between lookups.
                js.get_key_value(KV_BUCKET).await?
            } else {
                anyhow::bail!("kv lookup: {error}");
            }
        }
    };
    check_replicas(
        KV_BUCKET,
        replicas,
        store.stream.cached_info().config.num_replicas,
    )?;
    Ok(store)
}

// ---- Timeout subject helpers ----

fn timeout_token(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

pub fn promise_timeout_subject(origin: &str, promise_id: &str) -> String {
    format!(
        "workflow.timeouts.promise.{}.{}",
        timeout_token(origin),
        timeout_token(promise_id)
    )
}

pub fn task_timeout_subject(origin: &str, task_id: &str) -> String {
    format!(
        "workflow.timeouts.task.{}.{}",
        timeout_token(origin),
        timeout_token(task_id)
    )
}

pub fn schedule_timeout_subject(origin: &str, schedule_id: &str) -> String {
    format!(
        "workflow.timeouts.schedule.{}.{}",
        timeout_token(origin),
        timeout_token(schedule_id)
    )
}

#[cfg(test)]
mod tests {
    use super::validate_max_deliver;

    #[test]
    fn max_deliver_defaults_to_unlimited() {
        assert!(validate_max_deliver(None).is_ok());
    }

    #[test]
    fn max_deliver_rejects_non_positive_values() {
        assert!(validate_max_deliver(Some(0)).is_err());
        assert!(validate_max_deliver(Some(-1)).is_err());
        assert!(validate_max_deliver(Some(2)).is_ok());
    }
}
