//! Interoperability harness for the Rust SDK.
//!
//! worker --nats URL --http URL --group GROUP
//! client --nats URL --http URL --group GROUP --worker-sdk SDK --scenario SCENARIO --id ID
//!        [--codec native|url]
//! replay --nats URL --http URL --root-id ID
//! object|turn|actor --nats URL --http URL --group GROUP --steps JSON [--request-transport nats|connect]
//! signal --nats URL --http URL --group GROUP --steps JSON

use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::worker_subject;
use durable_nats_sdk::promises::CreateOptions;
use durable_nats_sdk::signals::{SignalBindOptions, SignalReceiveOptions, SignalSendOptions};
use durable_nats_sdk::wire::Value;
use serde_json::json;

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn required(args: &[String], name: &str) -> String {
    option(args, name).unwrap_or_else(|| panic!("missing {name}"))
}

fn emit(value: serde_json::Value) {
    println!("{value}");
}

fn url_value<T: serde::Serialize>(value: &T) -> Value {
    let bytes = serde_json::to_vec(value).expect("serialize value");
    Value {
        headers: None,
        data: Some(URL_SAFE_NO_PAD.encode(bytes)),
    }
}

fn url_decode<T: serde::de::DeserializeOwned>(value: &Value) -> Option<T> {
    let data = value.data.as_ref()?;
    if data.is_empty() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(data).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn signal_value(
    payload: &serde_json::Value,
    headers: Option<&serde_json::Map<String, serde_json::Value>>,
    codec_mode: &str,
) -> Value {
    let mut value = match codec_mode {
        "url" => url_value(payload),
        _ => codec::encode(payload).expect("encode signal payload"),
    };
    if let Some(headers) = headers {
        let mut map = std::collections::HashMap::new();
        for (key, value) in headers {
            if let Some(text) = value.as_str() {
                map.insert(key.clone(), text.to_owned());
            }
        }
        if !map.is_empty() {
            value.headers = Some(map);
        }
    }
    value
}

fn signal_payload(value: &Value, codec_mode: &str) -> Option<serde_json::Value> {
    if codec_mode == "url" {
        url_decode(value)
    } else {
        codec::decode(value).ok().flatten()
    }
}

fn signal_error(op: &str, error: &ClientError) -> serde_json::Value {
    let (status, code) = match error {
        ClientError::ServerReply { code, data, .. } => (
            Some(*code),
            data.get("code")
                .and_then(|value| value.as_str())
                .map(str::to_owned),
        ),
        ClientError::ServerError { code, .. } => (Some(*code), None),
        _ => (None, None),
    };
    json!({
        "op": op,
        "ok": false,
        "status": status,
        "code": code,
        "error": error.to_string(),
    })
}

fn register_all(client: &mut Client) {
    client.register("echo", |_ctx, args| async move {
        let mut values = args;
        if values.len() == 1 {
            if let Ok(Some(decoded)) = codec::decode::<Vec<Value>>(&values[0]) {
                values = decoded;
            }
        }
        Ok(values.into_iter().next().unwrap_or_default())
    });

    client.register("fail", |_ctx, _args| async move {
        Err(ClientError::Rejected("interop-boom".to_owned()))
    });

    client.register("slow", |_ctx, _args| async move {
        tokio::time::sleep(Duration::from_secs(120)).await;
        codec::encode(&"late")
    });

    client.register("wait", |ctx, _args| async move {
        // An unregistered target keeps the child remote: the local worker
        // leaves the task pending, the parent suspends, and the caller can
        // settle the child externally.
        let _ = ctx.rpc("gate", vec![]).await?;
        codec::encode(&"awake")
    });
}

async fn run_worker(args: &[String]) -> anyhow::Result<()> {
    let nats = required(args, "--nats");
    let http = required(args, "--http");
    let group = required(args, "--group");

    let config = ClientConfig::new(&nats, &http)
        .group(&group)
        .pid("interop-rust-worker");
    let mut client = Client::connect(config).await?;
    register_all(&mut client);

    emit(json!({"event": "ready", "sdk": "rust", "group": group}));
    client.start().await?;
    Ok(())
}

fn param_for(
    worker_sdk: &str,
    fn_name: &str,
    value: &serde_json::Value,
    codec_mode: &str,
) -> Value {
    match worker_sdk {
        "rust" => {
            let inner = codec::encode(value).expect("encode inner value");
            codec::encode(&vec![inner]).expect("encode rust args")
        }
        "python" => codec::encode(&json!({
            "func": fn_name,
            "args": [value],
            "kwargs": {},
        }))
        .expect("encode python param"),
        "elixir" => {
            if codec_mode == "url" {
                url_value(&vec![value])
            } else {
                codec::encode(&vec![value]).expect("encode elixir param")
            }
        }
        _ => codec::encode(&vec![value]).expect("encode ts param"),
    }
}

fn child_id(root_id: &str, worker_sdk: &str) -> String {
    let separator = if worker_sdk == "typescript" { "." } else { "/" };
    format!("{root_id}{separator}0")
}

async fn create_run(
    client: &Client,
    group: &str,
    worker_sdk: &str,
    fn_name: &str,
    root_id: &str,
    value: &serde_json::Value,
    codec_mode: &str,
) -> anyhow::Result<()> {
    let param = param_for(worker_sdk, fn_name, value, codec_mode);
    let target = format!("nats://{}", worker_subject(group));
    let opts = CreateOptions::new(root_id, i64::MAX)
        .param(param)
        .tag("workflow:fn", fn_name)
        .tag("workflow:target", &target);
    client.promises().create(opts).await?;
    Ok(())
}

async fn wait_for_promise(
    client: &Client,
    id: &str,
    timeout: Duration,
) -> anyhow::Result<durable_nats_sdk::wire::DurablePromise> {
    let deadline = Instant::now() + timeout;
    loop {
        let promise = client.promises().get(id).await?;
        if !promise.is_pending() || Instant::now() >= deadline {
            return Ok(promise);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_child(client: &Client, id: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if client.promises().get(id).await.is_ok() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn run_client(args: &[String]) -> anyhow::Result<()> {
    let started = Instant::now();
    let nats = required(args, "--nats");
    let http = required(args, "--http");
    let group = required(args, "--group");
    let worker_sdk = required(args, "--worker-sdk");
    let scenario = required(args, "--scenario");
    let root_id = required(args, "--id");
    let codec_mode = option(args, "--codec").unwrap_or_else(|| "native".to_owned());

    let config = ClientConfig::new(&nats, &http)
        .group(&group)
        .pid("interop-rust-client");
    let client = Client::connect(config).await?;

    let fn_name = match scenario.as_str() {
        "resolve" => "echo",
        "reject" => "fail",
        "unknown" => "slow",
        "external" => "wait",
        other => anyhow::bail!("unknown scenario {other}"),
    };
    let value = json!("interop-value");

    let mut result = json!({
        "client": "rust",
        "worker": worker_sdk,
        "scenario": scenario,
        "transport": {"request": "connect", "delivery": "nats"},
        "codec": codec_mode,
        "rootId": root_id,
    });

    if let Err(error) = create_run(
        &client,
        &group,
        &worker_sdk,
        fn_name,
        &root_id,
        &value,
        &codec_mode,
    )
    .await
    {
        result["outcome"] = json!("error");
        result["error"] = json!(error.to_string());
        emit(result);
        return Ok(());
    }

    if scenario == "external" {
        let child = child_id(&root_id, &worker_sdk);
        if !wait_for_child(&client, &child, Duration::from_secs(15)).await {
            result["outcome"] = json!("error");
            result["error"] = json!(format!("wait child {child} did not appear"));
            emit(result);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        let settle_value = codec::encode(&json!({"approved": true}))?;
        client.promises().resolve(&child, settle_value).await?;
    }

    if scenario == "unknown" {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let promise = client.promises().get(&root_id).await?;
        result["outcome"] = json!("unknown");
        result["observedState"] = json!(promise.state);
    } else {
        let promise = wait_for_promise(&client, &root_id, Duration::from_secs(20)).await?;
        if promise.state == "resolved" {
            let decoded: Option<serde_json::Value> = if worker_sdk == "rust" {
                codec::decode(&promise.value)?
            } else {
                url_decode(&promise.value)
            };
            result["outcome"] = json!("resolved");
            result["value"] = json!(decoded);
        } else {
            result["outcome"] = json!("rejected");
            result["observedState"] = json!(promise.state);
            result["error"] = json!(format!("{:?}", promise.value));
        }
    }

    result["durationMs"] = json!(started.elapsed().as_millis() as u64);
    emit(result);
    Ok(())
}

async fn run_replay(args: &[String]) -> anyhow::Result<()> {
    let nats = required(args, "--nats");
    let http = required(args, "--http");
    let root_id = required(args, "--root-id");
    let group = option(args, "--group").unwrap_or_else(|| "replay".to_owned());

    let config = ClientConfig::new(&nats, &http)
        .group(&group)
        .pid("interop-rust-replay");
    let mut client = Client::connect(config).await?;
    register_all(&mut client);

    match client.replay(&root_id).await {
        Ok(report) => {
            let outcome = match &report.outcome {
                durable_nats_sdk::replay::ReplayOutcome::Completed { .. } => "completed",
                durable_nats_sdk::replay::ReplayOutcome::Failed { .. } => "failed",
                durable_nats_sdk::replay::ReplayOutcome::Diverged { .. } => "diverged",
                durable_nats_sdk::replay::ReplayOutcome::NewEffect { .. } => "new_effect",
                durable_nats_sdk::replay::ReplayOutcome::Frontier { .. } => "frontier",
                durable_nats_sdk::replay::ReplayOutcome::Corrupt { .. } => "corrupt",
            };
            emit(json!({
                "reader": "rust",
                "rootId": root_id,
                "outcome": outcome,
                "detail": format!("{:?}", report.outcome),
                "calls": report.calls.len(),
            }));
        }
        Err(error) => emit(json!({
            "reader": "rust",
            "rootId": root_id,
            "outcome": "error",
            "detail": error.to_string(),
        })),
    }
    Ok(())
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Account {
    balance: i64,
    memo: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Deposit {
    amount: i64,
    memo: String,
}

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum ObjectStep {
    Deposit {
        key: String,
        input: Deposit,
        #[serde(rename = "commandId")]
        command_id: Option<String>,
        #[serde(rename = "delayMs")]
        delay_ms: Option<u64>,
        #[serde(rename = "leaseMs")]
        lease_ms: Option<u64>,
    },
    View {
        key: String,
    },
}

async fn object_client(args: &[String]) -> anyhow::Result<Client> {
    let nats = required(args, "--nats");
    let group = required(args, "--group");
    let config = ClientConfig::new(&nats, required(args, "--http")).group(&group);
    let client = match option(args, "--request-transport")
        .as_deref()
        .unwrap_or("nats")
    {
        "nats" => {
            let network = durable_nats_sdk::network::NatsNetwork::connect(&nats, group).await?;
            Client::try_with_network(config, std::sync::Arc::new(network))?
        }
        "connect" => Client::connect(config).await?,
        other => anyhow::bail!("unknown request transport {other}"),
    };
    Ok(client)
}

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum ActorStep {
    Submit {
        key: String,
        id: String,
        input: i64,
        method: Option<String>,
    },
    Steer {
        key: String,
        id: String,
        #[serde(rename = "instructionId")]
        instruction_id: String,
        value: String,
    },
    Delegate,
    Inspect {
        key: String,
    },
    Get {
        key: String,
        id: String,
    },
    Work {
        ledger: String,
        #[serde(default)]
        hold: bool,
    },
}

async fn run_actor(args: &[String]) -> anyhow::Result<()> {
    let client = object_client(args).await?;
    let counter = durable_nats_sdk::ObjectDefinition::new("counter", 0_i64)?;
    let steps: Vec<ActorStep> = serde_json::from_str(&required(args, "--steps"))?;
    let mut results = Vec::new();
    for step in steps {
        let record = match step {
            ActorStep::Submit {
                key,
                id,
                input,
                method,
            } => {
                client
                    .actor("counter", key)?
                    .submit(method.as_deref().unwrap_or("add"), &id, input)
                    .await?
            }
            ActorStep::Steer {
                key,
                id,
                instruction_id,
                value,
            } => {
                client
                    .actor("counter", key)?
                    .enqueue_instruction(&id, &instruction_id, value)
                    .await?
            }
            ActorStep::Inspect { key } => {
                let page = client.actor("counter", key)?.inspect(0, 1).await?;
                let [entry] = page.entries.as_slice() else {
                    anyhow::bail!("expected one actor entry");
                };
                results.push(json!({
                    "status":entry.status, "attempt":entry.attempt,
                    "checkpointIndex":entry.checkpoint_index,
                    "pendingInstructions":entry.pending_instructions,
                    "leaseExpirations":entry.lease_expirations,
                    "child":entry.child.as_ref().map(|c| [&c.name, &c.key, &c.invocation_id]),
                    "nextSequence":page.next_sequence,
                }));
                continue;
            }
            ActorStep::Delegate => {
                let mut worker = client.actor_worker(&counter)?;
                worker.register("delegate", |ctx, input: i64| {
                    Box::pin(async move {
                        let mut instructions: Vec<serde_json::Value> = ctx
                            .invocation()
                            .progress
                            .clone()
                            .map(serde_json::from_value)
                            .transpose()?
                            .unwrap_or_default();
                        for item in ctx.read_steering().await? {
                            instructions.push(json!([
                                item.sequence,
                                item.instruction_id,
                                item.instruction
                            ]));
                        }
                        if ctx.invocation().checkpoint_index == 0 {
                            ctx.checkpoint(&instructions).await?;
                        }
                        let id = &ctx.invocation().invocation_id;
                        let child = ctx.call_actor("counter", "child", "add", id, input).await?;
                        let settled = ctx.wait_for_child(&child).await?;
                        Ok(json!({"child":settled.result, "instructions":instructions}))
                    })
                })?;
                results.push(json!({"worked":worker.run_once().await?.is_some()}));
                continue;
            }
            ActorStep::Get { key, id } => client.actor("counter", key)?.get(&id).await?,
            ActorStep::Work { hold, ledger } => {
                let mut worker = client
                    .actor_worker(&counter)?
                    .with_lease(Duration::from_secs(2))?;
                worker.register("add", move |ctx, n: i64| {
                    let ledger = ledger.clone();
                    Box::pin(async move {
                        use std::io::Write;
                        let mut file = std::fs::OpenOptions::new()
                            .append(true)
                            .open(ledger)
                            .expect("open ledger");
                        let done = ctx
                            .invocation()
                            .progress
                            .as_ref()
                            .map_or(0, |p| p.as_i64().unwrap());
                        for i in (done + 1)..=n {
                            writeln!(
                                file,
                                "{} {} {i}",
                                ctx.invocation().invocation_id,
                                ctx.invocation().attempt
                            )
                            .expect("append effect");
                            ctx.state += 1;
                            ctx.checkpoint(i).await?;
                            if hold && i == 3 {
                                emit(json!({"checkpointed":true}));
                                std::io::stdout().flush().expect("flush checkpoint marker");
                                tokio::time::sleep(Duration::from_secs(60)).await;
                            }
                        }
                        Ok(ctx.state)
                    })
                })?;
                results.push(json!({"worked":worker.run_once().await?.is_some()}));
                continue;
            }
        };
        let mut result = json!({"status":record.status,"sequence":record.sequence,
            "attempt":record.attempt,"checkpointIndex":record.checkpoint_index});
        if let Some(value) = record.result {
            result["result"] = value;
        }
        results.push(result);
    }
    emit(json!({"sdk":"rust","steps":results}));
    Ok(())
}

async fn run_object(args: &[String], exclusive: bool) -> anyhow::Result<()> {
    let client = object_client(args).await?;
    let account = durable_nats_sdk::ObjectDefinition::new("account", Account::default())?;
    let steps: Vec<ObjectStep> = serde_json::from_str(&required(args, "--steps"))?;
    let mut results = Vec::new();
    for step in steps {
        let result = match step {
            ObjectStep::Deposit {
                key,
                input,
                command_id,
                delay_ms,
                lease_ms,
            } => {
                let handle = client.object(&account, key)?;
                let apply = |ctx: durable_nats_sdk::ObjectContext<'_, Account>, input: Deposit| {
                    ctx.state.balance += input.amount;
                    ctx.state.memo = input.memo;
                    Ok(ctx.state.clone())
                };
                if exclusive {
                    let mut options = durable_nats_sdk::ObjectTurnOptions::default();
                    if let Some(ms) = lease_ms {
                        options.lease = Duration::from_millis(ms);
                    }
                    handle
                        .with_turn_options(options)?
                        .call_exclusive(
                            "deposit",
                            input,
                            command_id.as_deref(),
                            async |ctx, input| {
                                if let Some(delay) = delay_ms {
                                    use std::io::Write;
                                    emit(json!({"entered":true}));
                                    std::io::stdout().flush().expect("flush entry marker");
                                    tokio::time::sleep(Duration::from_millis(delay)).await;
                                }
                                apply(ctx, input)
                            },
                        )
                        .await
                } else {
                    handle
                        .call("deposit", input, command_id.as_deref(), apply)
                        .await
                }
            }
            ObjectStep::View { key } => {
                client
                    .object(&account, key)?
                    .view(|ctx| ctx.state.clone())
                    .await
            }
        };
        results.push(match result {
            Ok(value) => json!({"ok":true,"value":value}),
            Err(ClientError::ObjectCommandConflict) => {
                json!({"ok":false,"code":"command_conflict"})
            }
            Err(error) => return Err(error.into()),
        });
    }
    emit(json!({"sdk":"rust","steps":results}));
    Ok(())
}

async fn run_signal(args: &[String]) -> anyhow::Result<()> {
    let nats = required(args, "--nats");
    let http = required(args, "--http");
    let group = required(args, "--group");
    let steps: Vec<serde_json::Value> = serde_json::from_str(&required(args, "--steps"))?;

    let config = ClientConfig::new(&nats, &http)
        .group(&group)
        .pid("interop-rust-signal");
    let client = Client::connect(config).await?;
    let signals = client.signals();

    let mut results = Vec::new();
    for step in steps {
        let op = step["op"].as_str().unwrap_or("");
        let codec_mode = step["codec"].as_str().unwrap_or("native");
        let inbox = step["inbox"].as_str().unwrap_or("");
        let signal = step["signal"].as_str().unwrap_or("");
        let message_id = step["messageId"].as_str().unwrap_or("");
        let result = match op {
            "send" => {
                let payload = step.get("payload").cloned().unwrap_or_else(|| json!({}));
                let value = signal_value(
                    &payload,
                    step.get("headers").and_then(|headers| headers.as_object()),
                    codec_mode,
                );
                let mut opts = SignalSendOptions::new(inbox, signal, message_id).payload(value);
                if let Some(generation) = step.get("generation").and_then(|value| value.as_u64()) {
                    opts = opts.generation(generation);
                }
                match signals.send(opts).await {
                    Ok(sent) => json!({
                        "op": op,
                        "ok": true,
                        "receipt": serde_json::to_value(&sent.receipt)?,
                        "duplicate": sent.duplicate,
                        "activeGeneration": sent.active_generation,
                    }),
                    Err(error) => signal_error(op, &error),
                }
            }
            "receive" => {
                let mut opts = SignalReceiveOptions::new(inbox, signal);
                if let Some(generation) = step.get("generation").and_then(|value| value.as_u64()) {
                    opts = opts.generation(generation);
                }
                if let Some(cursor) = step.get("cursor").and_then(|value| value.as_u64()) {
                    opts = opts.cursor(cursor);
                }
                if let Some(task_id) = step.get("taskId").and_then(|value| value.as_str()) {
                    opts = opts.task_id(task_id);
                }
                match signals.receive(opts).await {
                    Ok(received) => {
                        let message = match &received.message {
                            Some(delivery) => json!({
                                "receipt": serde_json::to_value(&delivery.receipt)?,
                                "payload": signal_payload(&delivery.payload, codec_mode),
                                "wirePayload": serde_json::to_value(&delivery.payload)?,
                            }),
                            None => serde_json::Value::Null,
                        };
                        json!({
                            "op": op,
                            "ok": true,
                            "message": message,
                            "replay": received.replay,
                            "activeGeneration": received.active_generation,
                            "compacted": received.compacted,
                        })
                    }
                    Err(error) => signal_error(op, &error),
                }
            }
            "bind" => {
                let generation = step["generation"].as_u64().unwrap_or(0);
                let task_id = step["taskId"].as_str().unwrap_or("");
                match signals
                    .bind(SignalBindOptions::new(inbox, generation, task_id))
                    .await
                {
                    Ok(bound) => json!({
                        "op": op,
                        "ok": true,
                        "inbox": bound.inbox,
                        "activeGeneration": bound.active_generation,
                        "taskId": bound.task_id,
                    }),
                    Err(error) => signal_error(op, &error),
                }
            }
            "receipt" => match signals.receipt(inbox, signal, message_id).await {
                Ok(found) => json!({
                    "op": op,
                    "ok": true,
                    "receipt": serde_json::to_value(&found.receipt)?,
                    "activeGeneration": found.active_generation,
                }),
                Err(error) => signal_error(op, &error),
            },
            "close" => match signals.close(inbox).await {
                Ok(closed) => json!({
                    "op": op,
                    "ok": true,
                    "inbox": closed.inbox,
                    "state": closed.state,
                }),
                Err(error) => signal_error(op, &error),
            },
            other => json!({"op": op, "ok": false, "error": format!("unknown op {other}")}),
        };
        results.push(result);
    }

    emit(json!({"sdk": "rust", "steps": results}));
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or("");
    match command {
        "worker" => run_worker(&args[1..]).await,
        "client" => run_client(&args[1..]).await,
        "replay" => run_replay(&args[1..]).await,
        "object" | "turn" => run_object(&args[1..], command == "turn").await,
        "actor" => run_actor(&args[1..]).await,
        "signal" => run_signal(&args[1..]).await,
        _ => anyhow::bail!(
            "usage: interop_harness <worker|client|replay|signal|object|turn|actor> ..."
        ),
    }
}
