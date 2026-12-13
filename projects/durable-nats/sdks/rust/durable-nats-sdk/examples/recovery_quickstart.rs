//! Recover an order on a replacement worker.
//!
//! The workflow reserves inventory in an external file ledger, then waits for
//! an approval promise. The smoke script stops the first worker after the
//! reservation child promise is resolved, settles approval while no worker is
//! running, and starts a second worker to finish the same order.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::wire::{DurablePromise, Value};
use durable_nats_sdk::worker::RegistrationOptions;
use serde::{Deserialize, Serialize};

const DEFAULT_GROUP: &str = "recovery-quickstart";
const DEFAULT_HTTP_URL: &str = "http://127.0.0.1:8080";
const DEFAULT_NATS_URL: &str = "nats://127.0.0.1:4222";
const DEFAULT_ORDER_ID: &str = "order-42";
const RESERVE_FUNCTION: &str = "reserve-inventory";
const WORKFLOW_FUNCTION: &str = "order-workflow";

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Reservation {
    order_id: String,
    reservation_id: String,
    worker_id: String,
    pid: u32,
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

struct Connection {
    nats_url: String,
    http_url: String,
    group: String,
}

impl Connection {
    fn parse(args: &[String]) -> Result<Self> {
        Ok(Self {
            nats_url: option(args, "--nats-url", DEFAULT_NATS_URL)?,
            http_url: option(args, "--http-url", DEFAULT_HTTP_URL)?,
            group: option(args, "--group", DEFAULT_GROUP)?,
        })
    }

    async fn connect(&self) -> Result<Client> {
        Ok(
            Client::connect(ClientConfig::new(&self.nats_url, &self.http_url).group(&self.group))
                .await?,
        )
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
      [--group NAME]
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

    let mut client = connection.connect().await?;
    register_functions(&mut client, &worker_id, &ledger_dir);

    if start_order {
        client
            .workflows()
            .start(&order_id, WORKFLOW_FUNCTION, &order_id)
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

fn register_functions(client: &mut Client, worker_id: &str, ledger_dir: &Path) {
    let worker_id = worker_id.to_owned();
    let ledger_dir = ledger_dir.to_path_buf();
    client.register_with_options(
        RESERVE_FUNCTION,
        move |_ctx, args| {
            let worker_id = worker_id.clone();
            let ledger_dir = ledger_dir.clone();
            async move {
                let order_id = order_argument(&args)?;
                let reservation = record_reservation(&ledger_dir, &order_id, &worker_id)
                    .map_err(|e| ClientError::Terminal(format!("ledger write failed: {e:#}")))?;
                codec::encode(&reservation)
            }
        },
        RegistrationOptions::new().not_idempotent(),
    );

    client.register(WORKFLOW_FUNCTION, |ctx, args| async move {
        let order_id = order_argument(&args)?;
        let receipt = ctx.step(RESERVE_FUNCTION, args).await?;
        let reservation: Reservation = codec::decode(&receipt)?
            .ok_or_else(|| ClientError::Terminal("missing reservation".into()))?;
        let decision = ctx.external(&format!("{order_id}-approval")).await?;
        let approval: Approval = codec::decode(&decision)?
            .ok_or_else(|| ClientError::Terminal("missing approval".into()))?;
        codec::encode(&OrderConfirmation {
            order_id,
            reservation_id: reservation.reservation_id,
            reserved_by: reservation.worker_id,
            approved_by: approval.approved_by,
        })
    });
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

fn record_reservation(ledger_dir: &Path, order_id: &str, worker_id: &str) -> Result<Reservation> {
    fs::create_dir_all(ledger_dir)?;
    let reservation = Reservation {
        order_id: order_id.to_owned(),
        reservation_id: format!("{order_id}-reservation"),
        worker_id: worker_id.to_owned(),
        pid: process::id(),
    };

    let mut entry = serde_json::to_vec(&reservation)?;
    entry.push(b'\n');
    let mut ledger = OpenOptions::new()
        .create(true)
        .append(true)
        .open(ledger_dir.join("reservations.jsonl"))?;
    ledger.write_all(&entry)?;
    ledger.sync_all()?;
    Ok(reservation)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn a_second_call_leaves_a_second_ledger_entry() -> Result<()> {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let ledger_dir = env::temp_dir().join(format!(
            "durable-recovery-ledger-{}-{unique}",
            process::id()
        ));

        let first = record_reservation(&ledger_dir, "order-test", "worker-a")?;
        let second = record_reservation(&ledger_dir, "order-test", "worker-b")?;

        let ledger = fs::read_to_string(ledger_dir.join("reservations.jsonl"))?;
        let records = ledger
            .lines()
            .map(serde_json::from_str::<Reservation>)
            .collect::<serde_json::Result<Vec<_>>>()?;
        assert_eq!(records, vec![first, second]);

        fs::remove_dir_all(ledger_dir)?;
        Ok(())
    }
}
