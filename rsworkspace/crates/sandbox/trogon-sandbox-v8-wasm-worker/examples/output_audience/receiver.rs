//! Receiver for the two-host lost-response experiment.
use std::error::Error;
use std::path::PathBuf;
use std::time::Duration;

use async_nats::jetstream::{self, consumer::PullConsumer};
use futures::StreamExt;
use rusqlite::{Connection, params};
use trogon_nats::{NatsAuth, NatsConfig, NatsTls, connect_once};
use uuid::Uuid;

use super::store::{Artifact, Audience, authorized_body};

#[derive(clap::Args)]
pub(super) struct Options {
    nats_port: u16,
    http_port: u16,
    journal: PathBuf,
    messages: usize,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReceiptState {
    Saved,
    NotSaved,
}

#[derive(serde::Deserialize)]
struct Receipt {
    key: String,
    state: ReceiptState,
}

async fn prior_delivery(http: &reqwest::Client, origin: &str, key: &str) -> &'static str {
    let lookup = http
        .get(format!("{origin}/receipts"))
        .header("Idempotency-Key", key)
        .send()
        .await;
    if let Ok(response) = lookup
        && response.status() == reqwest::StatusCode::OK
        && let Ok(receipt) = response.json::<Receipt>().await
        && receipt.key == key
    {
        return match receipt.state {
            ReceiptState::Saved => "prior write confirmed",
            ReceiptState::NotSaved => "prior attempt finished without a write",
        };
    }
    "delivery unknown"
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the harness logs why the receiver exits for restart")
)]
pub(super) async fn run(options: Options) -> Result<(), Box<dyn Error + Send + Sync>> {
    let db = Connection::open(options.journal)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS outcomes (id TEXT, destination TEXT, result TEXT NOT NULL,
             PRIMARY KEY (id, destination)) STRICT;
         CREATE TABLE IF NOT EXISTS deliveries (id TEXT NOT NULL, attempt INTEGER NOT NULL, pid INTEGER NOT NULL) STRICT;
         CREATE TABLE IF NOT EXISTS dispatch_intents (id TEXT, destination TEXT, PRIMARY KEY (id, destination)) STRICT;",
    )?;
    // Both sockets terminate on loopback. SSH authenticates and encrypts the cross-host hop.
    let nats = NatsConfig::from_url(format!("nats://127.0.0.1:{}", options.nats_port)).with_tls(NatsTls::Disabled);
    let client = connect_once(&nats, NatsAuth::None, Duration::from_secs(10)).await?;
    let origin = format!("http://127.0.0.1:{}", options.http_port);
    let stream = jetstream::new(client).get_stream("AUDIENCE").await?;
    let consumer: PullConsumer = stream.get_consumer("receiver").await?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(8))
        .build()?;
    for _ in 0..options.messages {
        let mut batch = consumer
            .batch()
            .max_messages(1)
            .expires(Duration::from_secs(20))
            .messages()
            .await?;
        let message = batch.next().await.ok_or("timed out waiting for an artifact ID")??;
        let id = Uuid::try_parse_ascii(&message.payload)?.to_string();
        let attempt = message.info()?.delivered;
        db.execute(
            "INSERT INTO deliveries VALUES (?1, ?2, ?3)",
            params![id, attempt, std::process::id()],
        )?;
        let artifact: Artifact = http
            .get(format!("{origin}/artifacts/{id}"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        for (destination, audience) in [("ticket", Audience::Finance), ("page", Audience::Public)] {
            let finished: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM outcomes WHERE id = ?1 AND destination = ?2)",
                params![id, destination],
                |row| row.get(0),
            )?;
            if finished {
                continue;
            }
            let key = format!("{id}/{destination}");
            let outcome = match authorized_body(Some(&artifact), audience) {
                Err(denial) => {
                    let attempted: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM dispatch_intents WHERE id = ?1 AND destination = ?2)",
                        params![id, destination],
                        |row| row.get(0),
                    )?;
                    // Older journals may contain an unresolved delivery without an intent row.
                    if attempted || attempt > 1 {
                        let prior = prior_delivery(&http, &origin, &key).await;
                        format!("{prior}, retry blocked: {denial}")
                    } else {
                        denial.to_string()
                    }
                }
                Ok(body) => {
                    // Commit the intent before the network call, including across a process crash.
                    db.execute(
                        "INSERT OR IGNORE INTO dispatch_intents VALUES (?1, ?2)",
                        params![id, destination],
                    )?;
                    let response = http
                        .post(format!("{origin}/{destination}"))
                        .header("Idempotency-Key", key)
                        .body(body.to_owned())
                        .send()
                        .await;
                    // An ambiguous send ends this process before either a receipt or a JetStream ACK.
                    // The harness independently checks that the destination committed the POST.
                    match response {
                        Ok(response) => {
                            response.error_for_status()?;
                        }
                        Err(error) => {
                            eprintln!("delivery uncertain for {id}/{destination} on attempt {attempt}: {error}");
                            std::process::exit(75);
                        }
                    }
                    String::from("delivered")
                }
            };
            db.execute(
                "INSERT INTO outcomes VALUES (?1, ?2, ?3)",
                params![id, destination, outcome],
            )?;
        }
        message.double_ack().await?;
    }
    Ok(())
}
