//! Recover an order on a replacement worker.
//!
//! The external ledger records every reservation. If the worker disappears
//! before the workflow records the receipt, query the ledger by the interrupted
//! child's provider key. Never repeat a reservation to discover its outcome.

#[path = "recovery_quickstart/ack_barrier.rs"]
mod ack_barrier;
#[path = "recovery_quickstart/ledger.rs"]
mod ledger;

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::{NatsNetwork, Network};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::{DurablePromise, Value};
use durable_nats_sdk::worker::RegistrationOptions;
use serde::{Deserialize, Serialize};

const DEFAULT_GROUP: &str = "recovery-quickstart";
const DEFAULT_HTTP_URL: &str = "http://127.0.0.1:8080";
const DEFAULT_NATS_URL: &str = "nats://127.0.0.1:4222";
const DEFAULT_ORDER_ID: &str = "order-42";
const RESERVE_FUNCTION: &str = "reserve-inventory";
const LOOKUP_FUNCTION: &str = "lookup-reservation";
const QUEUED_WORKFLOW: &str = "queued-order-workflow";
const WORKFLOW_FUNCTION: &str = "order-workflow";

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Reservation {
    order_id: String,
    reservation_id: String,
    worker_id: String,
    pid: u32,
    // Older, already settled quickstart receipts predate the provider key.
    #[serde(default)]
    provider_key: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    approved_by: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrderConfirmation {
    order_id: String,
    reservation_id: String,
    reserved_by: String,
    approved_by: String,
}

#[derive(Serialize, Deserialize)]
enum Lookup {
    Committed(Reservation),
    Unknown,
}

#[derive(Clone, Copy, PartialEq)]
enum Pause {
    None,
    BeforeDispatch,
    AfterDispatch,
    AfterCommit,
    BeforeAck,
    BeforeLookupAck,
}

impl Pause {
    fn parse(args: &[String]) -> Result<Self> {
        match option(args, "--pause", "none")?.as_str() {
            "none" => Ok(Self::None),
            "before-dispatch" => Ok(Self::BeforeDispatch),
            "after-dispatch" => Ok(Self::AfterDispatch),
            "after-commit" => Ok(Self::AfterCommit),
            "before-ack" => Ok(Self::BeforeAck),
            "before-lookup-ack" => Ok(Self::BeforeLookupAck),
            _ => bail!("unknown pause point"),
        }
    }

    async fn at(self, point: Self, dir: &Path) -> durable_nats_sdk::error::Result<()> {
        if self == point {
            fs::create_dir_all(dir)
                .and_then(|()| fs::File::create_new(dir.join("paused")))
                .map_err(|e| ClientError::Terminal(format!("cannot signal pause: {e}")))?;
            std::future::pending::<()>().await;
        }
        Ok(())
    }
}

struct Connection {
    nats_url: String,
    http_url: String,
    group: String,
    use_nats: bool,
}

impl Connection {
    fn parse(args: &[String]) -> Result<Self> {
        Ok(Self {
            nats_url: option(args, "--nats-url", DEFAULT_NATS_URL)?,
            http_url: option(args, "--http-url", DEFAULT_HTTP_URL)?,
            group: option(args, "--group", DEFAULT_GROUP)?,
            use_nats: match option(args, "--transport", "connect")?.as_str() {
                "connect" => false,
                "nats" => true,
                _ => bail!("expected --transport connect or nats"),
            },
        })
    }

    async fn connect(&self) -> Result<Client> {
        self.client(30_000, None).await
    }

    async fn client(&self, ttl: i64, barrier: Option<(String, PathBuf)>) -> Result<Client> {
        let config = ClientConfig::new(&self.nats_url, &self.http_url)
            .group(&self.group)
            .ttl(ttl);
        if !self.use_nats && barrier.is_none() {
            return Ok(Client::connect(config).await?);
        }
        let mut network: Arc<dyn Network> = if self.use_nats {
            Arc::new(NatsNetwork::connect(&self.nats_url, &self.group).await?)
        } else {
            Arc::new(ConnectNetwork::new(
                &self.nats_url,
                &self.group,
                &self.http_url,
            ))
        };
        if let Some((child_id, dir)) = barrier {
            network = ack_barrier::withhold_ack(network, child_id, dir);
        }
        Ok(Client::try_with_network(config, network)?)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        println!("{}", usage());
        return Ok(());
    }

    let command = args.remove(0);
    match command.as_str() {
        "worker" => worker(args).await,
        "wait-for" => wait_for(args).await,
        "approve" => approve(args).await,
        "await-result" => await_result(args).await,
        "help" | "-h" | "--help" => {
            println!("{}", usage());
            Ok(())
        }
        _ => bail!("unknown command {command:?}\n\n{}", usage()),
    }
}

fn usage() -> &'static str {
    "Usage:
  recovery_quickstart worker WORKER_ID [--order-id order-42] [--ledger DIR]
      [--start-order] [--nats-url URL] [--http-url URL]
      [--group NAME] [--transport connect|nats] [--queued] [--ttl-ms 30000]
      [--pause before-dispatch|after-dispatch|after-commit|before-ack|before-lookup-ack]
  recovery_quickstart wait-for PROMISE_ID pending|resolved [--timeout-secs 30]
      [--nats-url URL] [--http-url URL] [--group NAME]
  recovery_quickstart approve APPROVAL_ID [--approved-by NAME] [--nats-url URL]
      [--http-url URL] [--group NAME]
  recovery_quickstart await-result ORDER_ID [--timeout-secs 60] [--nats-url URL]
      [--http-url URL] [--group NAME]"
}

async fn worker(args: Vec<String>) -> Result<()> {
    let worker_id = positional(&args, 0, "worker id")?;
    ensure!(!worker_id.is_empty(), "worker id must not be empty");

    let connection = Connection::parse(&args)?;
    let order_id = option(&args, "--order-id", DEFAULT_ORDER_ID)?;
    validate_order_id(&order_id)?;
    let ledger_dir = PathBuf::from(option(&args, "--ledger", ".recovery-ledger")?);
    let start_order = flag(&args, "--start-order");

    let pause = Pause::parse(&args)?;
    let ttl = option(&args, "--ttl-ms", "30000")?.parse::<i64>()?;
    ensure!(ttl >= 2000, "worker lease must be at least 2000ms");
    let barrier = match pause {
        Pause::BeforeAck => Some((format!("{order_id}/0"), ledger_dir.clone())),
        Pause::BeforeLookupAck => Some((format!("{order_id}/1"), ledger_dir.clone())),
        _ => None,
    };
    let mut client = connection.client(ttl, barrier).await?;
    register_functions(&mut client, &worker_id, &ledger_dir, pause);

    if start_order {
        let workflow = if flag(&args, "--queued") {
            QUEUED_WORKFLOW
        } else {
            WORKFLOW_FUNCTION
        };
        client
            .workflows()
            .start(&order_id, workflow, &order_id)
            .await?;
        println!("started {order_id}; the first dispatch is scheduled by the server");
    }

    println!(
        "worker {worker_id} (pid {}) listening in group {}",
        process::id(),
        connection.group
    );
    std::io::stdout().flush()?;
    client.start().await?;
    Ok(())
}

fn order_argument(args: &[Value]) -> durable_nats_sdk::error::Result<String> {
    let [value] = args else {
        return Err(ClientError::Terminal("expected one order ID".into()));
    };
    let order_id: String =
        codec::decode(value)?.ok_or_else(|| ClientError::Terminal("missing order ID".into()))?;
    validate_order_id(&order_id).map_err(|e| ClientError::Terminal(e.to_string()))?;
    Ok(order_id)
}

fn register_functions(client: &mut Client, worker_id: &str, dir: &Path, pause: Pause) {
    let worker_id = worker_id.to_owned();
    let ledger_dir = dir.to_owned();
    client.register_with_options(
        RESERVE_FUNCTION,
        move |ctx, args| {
            let worker_id = worker_id.clone();
            let dir = ledger_dir.clone();
            async move {
                let order_id = order_argument(&args)?;
                pause.at(Pause::BeforeDispatch, &dir).await?;
                let reservation = ledger::reserve(
                    &dir,
                    &order_id,
                    &worker_id,
                    ctx.provider_key().as_str(),
                    pause,
                )
                .await
                .map_err(|e| ClientError::Terminal(format!("ledger write failed: {e:#}")))?;
                codec::encode(&reservation)
            }
        },
        RegistrationOptions::new()
            .not_idempotent()
            .retry_policy(RetryPolicy::no_retry()),
    );

    // Journal the lookup separately so another resume reuses the decision.
    let ledger_dir = dir.to_owned();
    client.register(LOOKUP_FUNCTION, move |_, args| {
        let dir = ledger_dir.clone();
        async move {
            let [arg] = args.as_slice() else {
                return Err(ClientError::Terminal("expected one lookup".into()));
            };
            let (order_id, key) = codec::decode::<(String, String)>(arg)?
                .ok_or_else(|| ClientError::Terminal("missing lookup".into()))?;
            let result = match ledger::lookup(&dir, &order_id, &key) {
                Ok(receipt) => Lookup::Committed(receipt),
                Err(_) => Lookup::Unknown,
            };
            codec::encode(&result)
        }
    });

    client.register(WORKFLOW_FUNCTION, |ctx, args| order(ctx, args, false));
    client.register(QUEUED_WORKFLOW, |ctx, args| order(ctx, args, true));
}

async fn order(
    ctx: durable_nats_sdk::context::Context,
    args: Vec<Value>,
    queued: bool,
) -> durable_nats_sdk::error::Result<Value> {
    let order_id = order_argument(&args)?;
    let result = if queued {
        let id = ctx.detached(RESERVE_FUNCTION, args).await?;
        ctx.await_handle(&id).await
    } else {
        ctx.step(RESERVE_FUNCTION, args).await
    };
    let reservation: Reservation = match result {
        Ok(receipt) => codec::decode(&receipt)?
            .ok_or_else(|| ClientError::Terminal("missing reservation".into()))?,
        Err(ClientError::Interrupted { child_id }) => {
            let key = ctx.provider_key_for_step(child_id);
            let query = codec::encode(&(&order_id, key.as_str()))?;
            let receipt = ctx.step(LOOKUP_FUNCTION, vec![query]).await?;
            match codec::decode::<Lookup>(&receipt)? {
                Some(Lookup::Committed(receipt))
                    if receipt.provider_key == key.as_str() && receipt.order_id == order_id =>
                {
                    receipt
                }
                _ => return Err(ClientError::Terminal("reservation outcome unknown".into())),
            }
        }
        Err(e) => return Err(e),
    };
    let decision = ctx.external(&format!("{order_id}-approval")).await?;
    let approval: Approval = codec::decode(&decision)?
        .ok_or_else(|| ClientError::Terminal("missing approval".into()))?;
    codec::encode(&OrderConfirmation {
        order_id,
        reservation_id: reservation.reservation_id,
        reserved_by: reservation.worker_id,
        approved_by: approval.approved_by,
    })
}

async fn wait_for(args: Vec<String>) -> Result<()> {
    let promise_id = positional(&args, 0, "promise id")?;
    let desired_state = positional(&args, 1, "desired state")?;
    ensure!(
        matches!(desired_state.as_str(), "pending" | "resolved"),
        "desired state must be pending or resolved"
    );
    let timeout_secs = option(&args, "--timeout-secs", "30")?
        .parse::<u64>()
        .context("invalid --timeout-secs")?;
    let connection = Connection::parse(&args)?;
    let client = connection.connect().await?;
    wait_for_state(&client, &promise_id, &desired_state, timeout_secs).await?;
    println!("promise {promise_id} is {desired_state}");
    Ok(())
}

async fn wait_for_state(
    client: &Client,
    promise_id: &str,
    desired_state: &str,
    timeout_secs: u64,
) -> Result<DurablePromise> {
    let promises = client.promises();
    let poll = async {
        loop {
            match promises.get(promise_id).await {
                Ok(promise) if promise.state == desired_state => return Ok(promise),
                Ok(promise) if promise.is_settled() => bail!(
                    "promise {promise_id} reached {} while waiting for {desired_state}",
                    promise.state
                ),
                Ok(_) | Err(ClientError::ServerError { code: 404, .. }) => {}
                Err(error) => return Err(error.into()),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(timeout_secs), poll)
        .await
        .map_err(|_| anyhow!("timed out waiting for {promise_id} to become {desired_state}"))?
}

async fn approve(args: Vec<String>) -> Result<()> {
    let approval_id = positional(&args, 0, "approval id")?;
    let approved_by = option(&args, "--approved-by", "release-manager")?;
    let connection = Connection::parse(&args)?;
    let client = connection.connect().await?;
    let approval = Approval { approved_by };
    let promise = client
        .promises()
        .resolve(&approval_id, codec::encode(&approval)?)
        .await?;
    println!("promise {} is {}", promise.id, promise.state);
    Ok(())
}

async fn await_result(args: Vec<String>) -> Result<()> {
    let order_id = positional(&args, 0, "order id")?;
    validate_order_id(&order_id)?;
    let timeout_secs = option(&args, "--timeout-secs", "60")?
        .parse::<u64>()
        .context("invalid --timeout-secs")?;
    let connection = Connection::parse(&args)?;
    let client = connection.connect().await?;
    let result = wait_for_state(&client, &order_id, "resolved", timeout_secs).await?;
    let confirmation: OrderConfirmation = codec::decode(&result.value)?
        .ok_or_else(|| anyhow!("order {order_id} returned no confirmation"))?;
    println!("{}", serde_json::to_string_pretty(&confirmation)?);
    Ok(())
}

fn validate_order_id(order_id: &str) -> Result<()> {
    ensure!(
        !order_id.is_empty()
            && order_id.len() <= 128
            && order_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "order id must contain only ASCII letters, digits, '-' or '_'"
    );
    Ok(())
}

fn positional(args: &[String], index: usize, label: &str) -> Result<String> {
    args.get(index)
        .cloned()
        .ok_or_else(|| anyhow!("missing {label}\n\n{}", usage()))
}

fn option(args: &[String], name: &str, default: &str) -> Result<String> {
    match args.iter().position(|arg| arg == name) {
        Some(index) => args
            .get(index + 1)
            .cloned()
            .ok_or_else(|| anyhow!("{name} requires a value")),
        None => Ok(default.to_owned()),
    }
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}
