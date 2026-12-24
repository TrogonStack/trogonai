//! Operator repair commands for requests quarantined by JetStream delivery caps.

use base64::{engine::general_purpose::STANDARD, Engine};
use clap::Args as ClapArgs;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

const WORKFLOW_STREAM: &str = "WORKFLOW";
const INTERNAL_REPLY_SUBJECT: &str = "workflow.internal.noreply";
const REQUEST_SUBJECT_PREFIX: &str = "workflow.requests.";
const REPAIR_REASON: &str = "max-deliveries";

fn repair_message_id(stream_seq: u64) -> String {
    format!("durable-repair-{stream_seq}")
}

fn payload_digest(payload: &[u8]) -> String {
    format!("{:x}", Sha256::digest(payload))
}

#[derive(ClapArgs, Debug)]
#[command(about = "Repair a request quarantined after max-deliveries")]
pub struct Args {
    /// NATS server URL
    #[arg(long, default_value = "nats://127.0.0.1:4222")]
    pub nats_url: String,

    /// WORKFLOW stream sequence from the max-deliveries advisory
    #[arg(long)]
    pub stream_seq: u64,

    /// Expected origin encoded in the retained request
    #[arg(long)]
    pub origin: String,

    /// Inspect the retained request without republishing it
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,

    /// Require the retained request to identify this task ID
    #[arg(long)]
    pub task_id: Option<String>,

    /// Require the retained request to identify this promise ID
    #[arg(long)]
    pub promise_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct Receipt {
    stream: &'static str,
    stream_seq: u64,
    message_id: String,
    reason: &'static str,
    payload_digest: String,
    subject: String,
    origin: String,
    kind: String,
    promise_id: Option<String>,
    task_id: Option<String>,
    published: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct RetainedIdentity {
    promise_id: Option<String>,
    task_id: Option<String>,
}

fn value_string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn targets_worker(data: &Value) -> bool {
    data.get("tags")
        .and_then(|tags| tags.get(durable_nats::protocol::TAG_TARGET))
        .and_then(Value::as_str)
        .is_some_and(|target| !target.is_empty())
}

fn create_identity(data: &Value) -> RetainedIdentity {
    let promise_id = value_string(&data["id"]);
    let task_id = if targets_worker(data) {
        promise_id.clone()
    } else {
        None
    };
    RetainedIdentity {
        promise_id,
        task_id,
    }
}

fn request_identity(envelope: &Value) -> RetainedIdentity {
    let kind = envelope["kind"].as_str().unwrap_or_default();
    let data = &envelope["data"];
    match kind {
        "promise.create" => create_identity(data),
        "task.create" if data["action"]["kind"] == "promise.create" => {
            create_identity(&data["action"]["data"])
        }
        "promise.settle" => RetainedIdentity {
            promise_id: value_string(&data["id"]),
            task_id: None,
        },
        "promise.register_callback" => RetainedIdentity {
            promise_id: value_string(&data["awaited"]),
            task_id: value_string(&data["awaiter"]),
        },
        "promise.register_listener" => RetainedIdentity {
            promise_id: value_string(&data["awaited"]),
            task_id: None,
        },
        kind if kind.starts_with("task.") => {
            let task_id = value_string(&data["id"]);
            RetainedIdentity {
                promise_id: task_id.clone(),
                task_id,
            }
        }
        _ => RetainedIdentity::default(),
    }
}

fn require_identity(
    label: &str,
    expected: &Option<String>,
    actual: &Option<String>,
) -> anyhow::Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    match actual {
        Some(actual) if actual == expected => Ok(()),
        Some(actual) => anyhow::bail!(
            "{label} mismatch: retained request identifies {actual:?}, expected {expected:?}"
        ),
        None => anyhow::bail!(
            "{label} mismatch: retained request has no {label}, expected {expected:?}"
        ),
    }
}

fn validate_repair_message(
    subject: &str,
    envelope: &Value,
    origin: &str,
) -> anyhow::Result<String> {
    subject
        .strip_prefix(REQUEST_SUBJECT_PREFIX)
        .filter(|token| !token.is_empty() && !token.contains('.'))
        .ok_or_else(|| anyhow::anyhow!("retained subject is not a workflow request: {subject}"))?;
    let retained_origin = envelope["head"]["workflow:origin"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("retained request omitted workflow:origin"))?;
    anyhow::ensure!(
        retained_origin == origin,
        "origin mismatch: advisory requested {:?}, retained request is {:?}",
        origin,
        retained_origin
    );
    let kind = envelope["kind"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("retained request omitted kind"))?
        .to_owned();
    Ok(kind)
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    anyhow::ensure!(!args.origin.is_empty(), "origin must not be empty");
    let nc = async_nats::connect(&args.nats_url)
        .await
        .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let response = nc
        .request(
            format!("$JS.API.STREAM.MSG.GET.{WORKFLOW_STREAM}"),
            serde_json::to_vec(&serde_json::json!({ "seq": args.stream_seq }))?.into(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("read stream sequence {}: {e}", args.stream_seq))?;
    let response: Value = serde_json::from_slice(&response.payload)?;
    if let Some(error) = response.get("error") {
        anyhow::bail!("stream lookup failed: {error}");
    }
    let message = response
        .get("message")
        .ok_or_else(|| anyhow::anyhow!("stream lookup omitted message"))?;
    let subject = message
        .get("subject")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("stream message omitted subject"))?
        .to_owned();
    let encoded = message
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("stream message omitted data"))?;
    let payload = STANDARD.decode(encoded)?;
    let payload_digest = payload_digest(&payload);
    let envelope: Value = serde_json::from_slice(&payload)?;
    let kind = validate_repair_message(&subject, &envelope, &args.origin)?;
    let identity = request_identity(&envelope);
    require_identity("task id", &args.task_id, &identity.task_id)?;
    require_identity("promise id", &args.promise_id, &identity.promise_id)?;

    if !args.dry_run {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Workflow-Reply-To", INTERNAL_REPLY_SUBJECT);
        let message_id = repair_message_id(args.stream_seq);
        headers.insert("Nats-Msg-Id", message_id.as_str());
        nc.publish_with_headers(subject.clone(), headers, payload.into())
            .await
            .map_err(|e| anyhow::anyhow!("republish request: {e}"))?;
        nc.flush().await?;
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&Receipt {
            stream: WORKFLOW_STREAM,
            stream_seq: args.stream_seq,
            message_id: repair_message_id(args.stream_seq),
            reason: REPAIR_REASON,
            payload_digest,
            subject,
            origin: args.origin,
            kind,
            promise_id: identity.promise_id,
            task_id: identity.task_id,
            published: !args.dry_run,
        })?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_serializes_repair_identity() {
        let receipt = Receipt {
            stream: WORKFLOW_STREAM,
            stream_seq: 7,
            message_id: repair_message_id(7),
            reason: REPAIR_REASON,
            payload_digest: payload_digest(b"payload"),
            subject: "workflow.requests.0".to_owned(),
            origin: "origin".to_owned(),
            kind: "promise.create".to_owned(),
            promise_id: Some("p1".to_owned()),
            task_id: Some("p1".to_owned()),
            published: false,
        };
        let json = serde_json::to_value(receipt).unwrap();
        assert_eq!(json["stream_seq"], 7);
        assert_eq!(json["message_id"], "durable-repair-7");
        assert_eq!(json["reason"], "max-deliveries");
        assert_eq!(json["promise_id"], "p1");
        assert_eq!(json["task_id"], "p1");
        assert_eq!(
            json["payload_digest"],
            "239f59ed55e737c77147cf55ad0c1b030b6d7ee748a7426952f9b852d5a935e5"
        );
        assert_eq!(json["published"], false);
    }

    #[test]
    fn repair_replay_has_an_internal_reply_route() {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Workflow-Reply-To", INTERNAL_REPLY_SUBJECT);
        headers.insert("Nats-Msg-Id", repair_message_id(7));
        assert_eq!(
            headers.get("Workflow-Reply-To").map(|value| value.as_str()),
            Some(INTERNAL_REPLY_SUBJECT)
        );
        assert_eq!(
            headers.get("Nats-Msg-Id").map(|value| value.as_str()),
            Some("durable-repair-7")
        );
    }

    #[test]
    fn repair_accepts_partitioned_request_subjects() {
        let envelope = serde_json::json!({
            "kind": "promise.create",
            "head": {"workflow:origin": "origin"}
        });
        assert_eq!(
            validate_repair_message("workflow.requests.3", &envelope, "origin").unwrap(),
            "promise.create"
        );
    }

    #[test]
    fn repair_rejects_timer_subjects() {
        let envelope = serde_json::json!({
            "kind": "task.timeout",
            "head": {"workflow:origin": "origin"}
        });
        let error =
            validate_repair_message("workflow.timeouts.task.origin.task", &envelope, "origin")
                .unwrap_err();
        assert!(error.to_string().contains("not a workflow request"));
    }

    #[test]
    fn targeted_create_identity_names_the_promise_and_task() {
        let envelope = serde_json::json!({
            "kind": "promise.create",
            "data": {
                "id": "p1",
                "tags": {"workflow:target": "nats://workers.orders"}
            }
        });
        assert_eq!(
            request_identity(&envelope),
            RetainedIdentity {
                promise_id: Some("p1".to_owned()),
                task_id: Some("p1".to_owned()),
            }
        );
    }

    #[test]
    fn task_timeout_identity_uses_the_retained_task_id() {
        let envelope = serde_json::json!({
            "kind": "task.timeout",
            "data": {"id": "p1", "version": 1, "type": 0, "timeoutAt": 123}
        });
        assert_eq!(
            request_identity(&envelope),
            RetainedIdentity {
                promise_id: Some("p1".to_owned()),
                task_id: Some("p1".to_owned()),
            }
        );
    }

    #[test]
    fn identity_filters_reject_the_wrong_item_before_publish() {
        let actual = Some("p1".to_owned());
        assert!(require_identity("task id", &Some("p1".to_owned()), &actual).is_ok());
        assert!(require_identity("task id", &Some("p2".to_owned()), &actual).is_err());
        assert!(require_identity("task id", &Some("p1".to_owned()), &None).is_err());
    }
}
