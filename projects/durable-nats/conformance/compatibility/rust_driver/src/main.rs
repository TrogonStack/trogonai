use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::engine::EngineInfo;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::Transport;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use serde_json::{json, Value as JsonValue};

fn args() -> HashMap<String, String> {
    let mut parsed = HashMap::new();
    let mut items = std::env::args().skip(1);
    while let Some(key) = items.next() {
        let key = key
            .strip_prefix("--")
            .unwrap_or_else(|| panic!("unexpected argument: {key}"));
        let value = items
            .next()
            .unwrap_or_else(|| panic!("missing value for --{key}"));
        parsed.insert(key.to_owned(), value);
    }
    parsed
}

fn required(args: &HashMap<String, String>, name: &str) -> String {
    args.get(name)
        .unwrap_or_else(|| panic!("--{name} is required"))
        .clone()
}

fn emit(payload: JsonValue) {
    println!("{payload}");
}

fn decode(value: &Value) -> JsonValue {
    codec::decode::<JsonValue>(value)
        .ok()
        .flatten()
        .unwrap_or(JsonValue::Null)
}

fn note_invocation(log: &Option<String>, event: &str, function: &str) {
    note_invocation_detail(log, event, function, None);
}

fn note_invocation_detail(log: &Option<String>, event: &str, function: &str, detail: Option<&str>) {
    if let Some(path) = log {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let suffix = detail.map(|value| format!(":{value}")).unwrap_or_default();
            let _ = writeln!(file, "{event}:{function}{suffix}");
        }
    }
}

fn engine_discovery(info: Option<EngineInfo>) -> JsonValue {
    match info {
        Some(info) => json!({
            "protocolVersion": info.protocol_version,
            "capabilities": info.capabilities,
        }),
        None => JsonValue::Null,
    }
}

async fn connect(args: &HashMap<String, String>) -> anyhow::Result<Client> {
    let config = ClientConfig::new(required(args, "nats-url"), required(args, "http-url"))
        .group(required(args, "group"))
        .pid(required(args, "pid"));
    Ok(Client::connect(config).await?)
}

async fn task_record(args: &HashMap<String, String>, task_id: &str) -> anyhow::Result<JsonValue> {
    let network = Arc::new(ConnectNetwork::new(
        required(args, "nats-url"),
        required(args, "group"),
        required(args, "http-url"),
    ));
    let transport = Transport::new(network, required(args, "group"));
    let response = transport.send("task.get", json!({ "id": task_id })).await?;
    Ok(response
        .data
        .get("task")
        .cloned()
        .unwrap_or_else(|| json!({})))
}

async fn wait_for_state(
    args: &HashMap<String, String>,
    task_id: &str,
    expected: &str,
    timeout: Duration,
) -> anyhow::Result<JsonValue> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(task) = task_record(args, task_id).await {
            if task.get("state").and_then(JsonValue::as_str) == Some(expected) {
                return Ok(task);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("task {task_id} did not reach {expected}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn run_worker(args: &HashMap<String, String>) -> anyhow::Result<()> {
    let mode = required(args, "mode");
    let label = Arc::new(required(args, "worker-label"));
    let log = args.get("invocation-log").cloned();
    let nats_url = required(args, "nats-url");
    let http_url = required(args, "http-url");
    let group = required(args, "group");
    let required_capabilities = if mode == "gated" || mode == "mixed-gated" {
        vec![durable_nats_sdk::ENGINE_INFO_CAPABILITY.to_owned()]
    } else {
        Vec::new()
    };
    let network = Arc::new(ConnectNetwork::new(
        nats_url.clone(),
        group.clone(),
        http_url,
    ));
    let transport = Arc::new(Transport::new(network, group.clone()));
    let mut registry = Registry::new();

    registry.register("compat_step", |_ctx, args| async move {
        let value: i64 = args
            .first()
            .and_then(|value| codec::decode(value).ok().flatten())
            .unwrap_or(0);
        Ok(codec::encode(&(value * 2))?)
    });
    registry.register("compat_child", |_ctx, args| async move {
        let value: JsonValue = args
            .first()
            .and_then(|value| codec::decode(value).ok().flatten())
            .unwrap_or(JsonValue::Null);
        Ok(codec::encode(&json!({ "child": value }))?)
    });
    {
        let label = label.clone();
        let log = log.clone();
        registry.register("compat_mixed", move |_ctx, args| {
            let label = label.clone();
            let log = log.clone();
            async move {
                let value: JsonValue = args
                    .first()
                    .and_then(|value| codec::decode(value).ok().flatten())
                    .unwrap_or(JsonValue::Null);
                note_invocation_detail(&log, "complete", "compat_mixed", Some(&value.to_string()));
                Ok(codec::encode(&json!({
                    "worker": label.as_str(),
                    "value": value,
                }))?)
            }
        });
    }
    {
        let log = log.clone();
        registry.register("compat_gated", move |_ctx, _args| {
            let log = log.clone();
            async move {
                note_invocation(&log, "user-code", "compat_gated");
                Ok(codec::encode(&"gated")?)
            }
        });
    }
    {
        let label = label.clone();
        let log = log.clone();
        registry.register("compat_simple", move |ctx, args| {
            let label = label.clone();
            let log = log.clone();
            async move {
                note_invocation(&log, "start", "compat_simple");
                let value: JsonValue = args
                    .first()
                    .and_then(|value| codec::decode(value).ok().flatten())
                    .unwrap_or(JsonValue::Null);
                let stepped: JsonValue = decode(
                    &ctx.step("compat_step", vec![codec::encode(&value)?])
                        .await?,
                );
                let child: JsonValue = decode(
                    &ctx.rpc("compat_child", vec![codec::encode(&stepped)?])
                        .await?,
                );
                note_invocation(&log, "complete", "compat_simple");
                Ok(codec::encode(&json!({
                    "worker": label.as_str(),
                    "value": value,
                    "stepped": stepped,
                    "child": child,
                }))?)
            }
        });
    }
    {
        let label = label.clone();
        let log = log.clone();
        registry.register("compat_external", move |ctx, args| {
            let label = label.clone();
            let log = log.clone();
            async move {
                note_invocation(&log, "start", "compat_external");
                let wait_id: String = args
                    .first()
                    .and_then(|value| codec::decode(value).ok().flatten())
                    .unwrap_or_default();
                let decision = decode(&ctx.external(&wait_id).await?);
                note_invocation(&log, "complete", "compat_external");
                Ok(codec::encode(&json!({
                    "decision": decision,
                    "completedBy": label.as_str(),
                }))?)
            }
        });
    }
    {
        let label = label.clone();
        let log = log.clone();
        registry.register("compat_timer", move |ctx, args| {
            let label = label.clone();
            let log = log.clone();
            async move {
                note_invocation(&log, "start", "compat_timer");
                let millis: u64 = args
                    .first()
                    .and_then(|value| codec::decode(value).ok().flatten())
                    .unwrap_or(0);
                ctx.sleep(Duration::from_millis(millis)).await?;
                note_invocation(&log, "complete", "compat_timer");
                Ok(codec::encode(&json!({
                    "timer": "fired",
                    "completedBy": label.as_str(),
                }))?)
            }
        });
    }

    let config = WorkerConfig::new(nats_url, group, required(args, "pid"), 30_000)
        .required_capabilities(required_capabilities);
    let worker = Arc::new(Worker::new(
        config,
        registry,
        transport,
        Arc::new(DependencyMap::new()),
    ));
    let worker_task = worker.clone();
    let mut task = tokio::spawn(async move { worker_task.start().await });
    tokio::select! {
        joined = &mut task => {
            match joined {
                Ok(Err(ClientError::EngineIncompatible { message, status, missing_capabilities, .. })) => {
                    emit(json!({
                        "event": "startup-error",
                        "role": "worker",
                        "mode": mode,
                        "type": "ClientError::EngineIncompatible",
                        "message": message,
                        "status": status,
                        "missingCapabilities": missing_capabilities,
                        "userCodeCalls": 0,
                    }));
                }
                Ok(Err(error)) => {
                    emit(json!({
                        "event": "startup-error",
                        "role": "worker",
                        "mode": mode,
                        "type": "ClientError",
                        "message": error.to_string(),
                        "status": JsonValue::Null,
                        "missingCapabilities": [],
                        "userCodeCalls": 0,
                    }));
                }
                Ok(Ok(())) => {
                    emit(json!({
                        "event": "worker-exited",
                        "role": "worker",
                        "mode": mode,
                    }));
                }
                Err(error) => {
                    emit(json!({
                        "event": "startup-error",
                        "role": "worker",
                        "mode": mode,
                        "type": "JoinError",
                        "message": error.to_string(),
                        "status": JsonValue::Null,
                        "missingCapabilities": [],
                        "userCodeCalls": 0,
                    }));
                }
            }
        }
        _ = tokio::time::sleep(Duration::from_millis(2_000)) => {
            let info = worker.engine_info();
            let worker_discovery_probe = info.is_some();
            emit(json!({
                "event": "ready",
                "role": "worker",
                "mode": mode,
                "workerDiscoveryProbe": worker_discovery_probe,
                "workerDiscovery": engine_discovery(info),
                "workerSubscribed": true,
            }));
            let _ = task.await;
        }
    }
    Ok(())
}

async fn run_simple(args: &HashMap<String, String>) -> anyhow::Result<()> {
    let client = connect(args).await?;
    let root_id = required(args, "root-id");
    let value: JsonValue = serde_json::from_str(&required(args, "value-json"))?;
    let handle = client
        .workflows()
        .start(&root_id, "compat_simple", &value)
        .await?;
    let result = decode(&handle.await_result().await?);
    let final_promise = client.workflows().get(&root_id).await?;
    let task = task_record(args, &root_id).await?;
    emit(json!({
        "role": "run-simple",
        "result": result,
        "finalState": final_promise.state,
        "taskState": task.get("state").cloned().unwrap_or(JsonValue::Null),
    }));
    Ok(())
}

async fn run_mixed(args: &HashMap<String, String>) -> anyhow::Result<()> {
    let client = connect(args).await?;
    let root_id = required(args, "root-id");
    let value: JsonValue = serde_json::from_str(&required(args, "value-json"))?;
    let handle = client
        .workflows()
        .start(&root_id, "compat_mixed", &value)
        .await?;
    let result = decode(&handle.await_result().await?);
    let final_promise = client.workflows().get(&root_id).await?;
    let task = task_record(args, &root_id).await?;
    emit(json!({
        "role": "run-mixed",
        "result": result,
        "finalState": final_promise.state,
        "taskState": task.get("state").cloned().unwrap_or(JsonValue::Null),
    }));
    Ok(())
}

async fn start_retained(args: &HashMap<String, String>, kind: &str) -> anyhow::Result<()> {
    let client = connect(args).await?;
    let root_id = required(args, "root-id");
    let (function, function_arg) = if kind == "timer" {
        (
            "compat_timer",
            json!(required(args, "sleep-ms").parse::<u64>()?),
        )
    } else {
        ("compat_external", json!(required(args, "wait-id")))
    };
    client
        .workflows()
        .start(&root_id, function, &function_arg)
        .await?;
    let task = wait_for_state(args, &root_id, "suspended", Duration::from_secs(20)).await?;
    let workflow = client.workflows().get(&root_id).await?;
    if kind == "timer" {
        let timer = client.promises().get(&required(args, "timer-id")).await?;
        emit(json!({
            "role": "start-timer",
            "taskState": task.get("state").cloned().unwrap_or(JsonValue::Null),
            "timerState": timer.state,
            "workflowState": workflow.state,
        }));
    } else {
        let wait = client.promises().get(&required(args, "wait-id")).await?;
        emit(json!({
            "role": "start-retained",
            "taskState": task.get("state").cloned().unwrap_or(JsonValue::Null),
            "waitState": wait.state,
            "workflowState": workflow.state,
        }));
    }
    Ok(())
}

async fn inspect_retained(args: &HashMap<String, String>, kind: &str) -> anyhow::Result<()> {
    let client = connect(args).await?;
    let root_id = required(args, "root-id");
    let task = task_record(args, &root_id).await?;
    let workflow = client.workflows().get(&root_id).await?;
    let mut payload = json!({
        "role": "inspect-retained",
        "taskState": task.get("state").cloned().unwrap_or(JsonValue::Null),
        "taskResumes": task.get("resumes").cloned().unwrap_or_else(|| json!([])),
        "workflowState": workflow.state,
    });
    if kind == "timer" {
        let timer = client.promises().get(&required(args, "timer-id")).await?;
        payload["timerState"] = json!(timer.state);
        payload["timerSettledAt"] = json!(timer.settled_at);
    } else {
        let wait = client.promises().get(&required(args, "wait-id")).await?;
        payload["waitState"] = json!(wait.state);
    }
    emit(payload);
    Ok(())
}

async fn settle_wait(args: &HashMap<String, String>) -> anyhow::Result<()> {
    let client = connect(args).await?;
    let value: JsonValue = serde_json::from_str(&required(args, "value-json"))?;
    let wait = client
        .promises()
        .resolve(&required(args, "wait-id"), codec::encode(&value)?)
        .await?;
    emit(json!({
        "role": "settle-wait",
        "waitState": wait.state,
    }));
    Ok(())
}

async fn await_result(args: &HashMap<String, String>) -> anyhow::Result<()> {
    let client = connect(args).await?;
    let root_id = required(args, "root-id");
    let function = required(args, "fn-name");
    let function_args: JsonValue = serde_json::from_str(&required(args, "args-json"))?;
    let function_arg = match function_args {
        JsonValue::Array(mut values) if values.len() == 1 => values.remove(0),
        other => other,
    };
    let handle = client
        .workflows()
        .start(&root_id, &function, &function_arg)
        .await?;
    let result = decode(&handle.await_result().await?);
    let final_promise = client.workflows().get(&root_id).await?;
    let task = task_record(args, &root_id).await?;
    emit(json!({
        "role": "await-result",
        "result": result,
        "finalState": final_promise.state,
        "taskState": task.get("state").cloned().unwrap_or(JsonValue::Null),
    }));
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = args();
    match required(&args, "role").as_str() {
        "worker" => run_worker(&args).await,
        "run-simple" => run_simple(&args).await,
        "run-mixed" => run_mixed(&args).await,
        "start-retained" => start_retained(&args, "external").await,
        "start-timer" => start_retained(&args, "timer").await,
        "inspect-retained" => inspect_retained(&args, "external").await,
        "inspect-timer" => inspect_retained(&args, "timer").await,
        "settle-wait" => settle_wait(&args).await,
        "await-result" => await_result(&args).await,
        other => anyhow::bail!("unknown role: {other}"),
    }
}
