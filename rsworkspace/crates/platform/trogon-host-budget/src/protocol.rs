//! Newline-delimited JSON over a Unix socket.
//!
//! Client EOF cancels the request. A running Linux lease remains reserved until
//! the supervisor confirms that its process family is gone.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::lane::Lane;
use crate::ledger::{LaneUse, LeaseId, Request};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientMsg {
    Acquire(Request),
    /// Lease `Request` at once for the connecting process itself, which already runs
    /// (a process that executes wasm in itself), until the connection closes. The daemon
    /// measures that one process and launches nothing.
    Hold(Request),
    Launch {
        endpoint: std::path::PathBuf,
    },
    Signal {
        signal: i32,
    },
    Status,
    /// After a daemon restart: take back the lease whose command still runs in `scope`
    /// (from [`ServerMsg::Granted`]) and report how it ends.
    Reclaim {
        scope: String,
        request: Request,
    },
    /// Give back a lease the daemon kept after it could not confirm cleanup.
    ForceRelease {
        lease: LeaseId,
    },
    /// The client has the code from [`ServerMsg::Exited`]. Only then does the daemon
    /// count the lease as ended cleanly; it closes the connection once it is logged.
    Collected,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ServerMsg {
    Queued {
        lease: LeaseId,
        position: usize,
    },
    Granted {
        lease: LeaseId,
        cpu: u32,
        /// `CARGO_MAKEFLAGS` for the host jobserver, when the daemon runs one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jobserver: Option<String>,
        /// The systemd scope the command runs in (cgroup isolation), for
        /// [`ClientMsg::Reclaim`] if the daemon restarts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
    },
    Released,
    Refused {
        reason: String,
    },
    Exited {
        code: i32,
    },
    Failed {
        reason: String,
    },
    Status(Status),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub lanes: Vec<LaneView>,
    pub mem_total_mb: u64,
    pub mem_used_mb: u64,
    pub available_mb: Option<u64>,
    pub memory_pressure_avg10: Option<f64>,
    pub leases: Vec<LeaseView>,
    pub queued: Vec<LeaseView>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LaneView {
    #[serde(flatten)]
    pub lane: Lane,
    #[serde(flatten)]
    pub usage: LaneUse,
    /// Tokens sitting in a pool lane's jobserver (Linux only).
    pub free_tokens: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LeaseView {
    pub lease: LeaseId,
    #[serde(flatten)]
    pub request: Request,
    pub pid: Option<u32>,
    pub rss_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup: Option<std::path::PathBuf>,
    /// Still reserved because cleanup could not be confirmed; see `release --force`.
    pub retained: bool,
}

pub type Reader = Lines<BufReader<OwnedReadHalf>>;

pub fn split(stream: UnixStream) -> (Reader, OwnedWriteHalf) {
    let (r, w) = stream.into_split();
    (BufReader::new(r).lines(), w)
}

pub async fn send<T: Serialize>(w: &mut (impl AsyncWrite + Unpin), msg: &T) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(msg)?;
    line.push(b'\n');
    w.write_all(&line).await?;
    Ok(())
}

/// The next message, or `None` when the peer closed the connection.
pub async fn recv<T: DeserializeOwned>(r: &mut Reader) -> anyhow::Result<Option<T>> {
    match r.next_line().await? {
        Some(line) => Ok(Some(serde_json::from_str(&line)?)),
        None => Ok(None),
    }
}
