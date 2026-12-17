use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use async_nats::{HeaderMap, Message};
use clap::Parser;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use trogon_nats::client::{FlushClient, PublishClient, SubscribeClient};
use trogon_sandbox_contract::WorkerId;
use trogon_sandbox_protocol::{nats_connect, subjects};
use trogon_sandbox_workspace_slots::{
    BranchName, RepositoryId, Reservation, ReservationId, Revision, SlotError, SlotPool,
};

use crate::constants::MAX_IN_FLIGHT;

#[derive(Parser)]
#[command(about = "Serve a host workspace pool to authorized NATS clients")]
struct Args {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    worker: WorkerId,
    #[arg(
        long,
        env = "TROGON_SANDBOX_NATS_URL",
        default_value = "nats://127.0.0.1:4222",
        hide_env_values = true
    )]
    nats_url: String,
    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "TROGON_SANDBOX_NATS_CREDS_FILE")]
    nats_creds_file: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Acquire {
    id: ReservationId,
    repository: RepositoryId,
    revision: Revision,
    branch: Option<BranchName>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    id: ReservationId,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Response {
    Acquired { reservation: Reservation },
    Released,
    Rejected { reason: Rejection },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Rejection {
    InvalidRequest,
    UnknownRepository,
    RevisionUnavailable,
    Exhausted,
    Busy,
    Released,
    ReservationNotFound,
    ReservationMismatch,
    Interrupted,
    AcquireFailed,
    ReleaseFailed,
    PoolUnavailable,
}

impl Rejection {
    fn from_slot_error(error: SlotError, fallback: Self) -> Self {
        match error {
            SlotError::UnknownRepository(_) => Self::UnknownRepository,
            SlotError::RevisionUnavailable => Self::RevisionUnavailable,
            SlotError::Exhausted => Self::Exhausted,
            SlotError::Busy => Self::Busy,
            SlotError::Released => Self::Released,
            SlotError::ReservationNotFound => Self::ReservationNotFound,
            SlotError::ReservationMismatch => Self::ReservationMismatch,
            SlotError::Interrupted => Self::Interrupted,
            _ => fallback,
        }
    }
}

#[derive(Clone, Copy)]
enum Verb {
    Acquire,
    Release,
}

impl Verb {
    fn execute(self, pool: &SlotPool, payload: &[u8]) -> Response {
        if payload.len() > 4096 {
            return Response::Rejected {
                reason: Rejection::InvalidRequest,
            };
        }
        let response = match self {
            Self::Acquire => serde_json::from_slice::<Acquire>(payload)
                .map_err(|_| Rejection::InvalidRequest)
                .and_then(|req| {
                    pool.acquire_with_id(req.id, &req.repository, &req.revision, req.branch.as_ref())
                        .map(|reservation| Response::Acquired { reservation })
                        .map_err(|error| Rejection::from_slot_error(error, Rejection::AcquireFailed))
                }),
            Self::Release => serde_json::from_slice::<Release>(payload)
                .map_err(|_| Rejection::InvalidRequest)
                .and_then(|req| {
                    pool.release(req.id)
                        .map(|()| Response::Released)
                        .map_err(|error| Rejection::from_slot_error(error, Rejection::ReleaseFailed))
                }),
        };
        response.unwrap_or_else(|reason| Response::Rejected { reason })
    }
}

pub async fn run() -> Result<()> {
    let args = Args::parse();
    let config = File::open(&args.config).context("open workspace slot pool configuration")?;
    let pool = Arc::new(SlotPool::open(
        serde_json::from_reader(config).context("read workspace slot pool configuration")?,
    )?);
    let client = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
        .await
        .map_err(|source| {
            anyhow::anyhow!(
                "connect workspace slots to NATS at {}: {source}",
                nats_connect::redact_server_userinfo(&args.nats_url)
            )
        })?;
    serve(client, pool, args.worker).await
}

async fn serve<N: SubscribeClient + PublishClient + FlushClient>(
    client: N,
    pool: Arc<SlotPool>,
    worker: WorkerId,
) -> Result<()>
where
    N::SubscribeError: 'static,
    N::PublishError: 'static,
    N::FlushError: 'static,
{
    let mut acquire = client
        .subscribe(subjects::worker_workspace_slot_acquire(&worker))
        .await?;
    let mut release = client
        .subscribe(subjects::worker_workspace_slot_release(&worker))
        .await?;
    client.flush().await?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let mut jobs = JoinSet::new();
    loop {
        let (verb, message) = tokio::select! {
            biased;
            result = &mut interrupt => { result.context("listen for interrupt")?; break; }
            _ = terminate.recv() => break,
            Some(result) = jobs.join_next(), if !jobs.is_empty() => { result??; continue; }
            msg = release.next(), if jobs.len() < MAX_IN_FLIGHT => (Verb::Release, msg),
            // A slow fetch must leave capacity to release a completed slot.
            msg = acquire.next(), if jobs.len() + 1 < MAX_IN_FLIGHT => (Verb::Acquire, msg),
        };
        let msg = message.context("workspace slot subscription closed")?;
        let (client, pool) = (client.clone(), pool.clone());
        jobs.spawn(async move { reply(&client, &pool, verb, msg).await });
    }
    while let Some(result) = jobs.join_next().await {
        result??;
    }
    client.flush().await?;
    Ok(())
}

async fn reply<N: PublishClient>(client: &N, pool: &Arc<SlotPool>, verb: Verb, message: Message) -> Result<()>
where
    N::PublishError: 'static,
{
    let Some(inbox) = message.reply.filter(|subject| subject.starts_with("_INBOX.")) else {
        return Ok(());
    };
    let pool = pool.clone();
    let response = tokio::task::spawn_blocking(move || verb.execute(&pool, &message.payload))
        .await
        .unwrap_or(Response::Rejected {
            reason: Rejection::PoolUnavailable,
        });
    client
        .publish_with_headers(inbox, HeaderMap::new(), serde_json::to_vec(&response)?.into())
        .await?;
    Ok(())
}
