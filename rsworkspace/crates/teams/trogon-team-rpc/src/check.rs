//! Bounded loopback status probe for the Team host process itself.

use std::{net::SocketAddr, time::Duration};

use anyhow::{Result, ensure};
use clap::Parser;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

/// Fixed innocuous status path shared with the Console listener.
pub(super) const LIVENESS_PATH: &str = "/-/liveness";

const BUDGET: Duration = Duration::from_secs(2);
const RESPONSE_LIMIT: usize = 1024;

/// Probe the local Team host status endpoint and exit.
#[derive(Parser, Debug)]
#[command(about = "Confirm the local Team host is serving status")]
pub(super) struct Options {
    /// Console upstream address on loopback.
    #[arg(long)]
    listen: SocketAddr,
}

pub(super) async fn run(options: Options) -> Result<()> {
    ensure!(options.listen.ip().is_loopback(), "status probe requires loopback");
    ensure!(options.listen.port() != 0, "status probe requires an explicit port");
    let healthy = timeout(BUDGET, probe(options.listen))
        .await
        .map_err(|_| anyhow::anyhow!("status probe timed out"))??;
    ensure!(healthy, "Team host is not serving status");
    Ok(())
}

async fn probe(listen: SocketAddr) -> Result<bool> {
    let mut stream = TcpStream::connect(listen).await?;
    let host = listen.to_string();
    let request = format!("GET {LIVENESS_PATH} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut buf = Vec::new();
    stream.take(RESPONSE_LIMIT as u64 + 1).read_to_end(&mut buf).await?;
    Ok(buf.len() <= RESPONSE_LIMIT && response_is_healthy(std::str::from_utf8(&buf).unwrap_or("")))
}

fn response_is_healthy(response: &str) -> bool {
    let Some((headers, body)) = response.split_once("\r\n\r\n") else {
        return false;
    };
    let Some(status) = headers.lines().next() else {
        return false;
    };
    body.is_empty() && matches!(status, "HTTP/1.1 200 OK" | "HTTP/1.0 200 OK")
}

#[cfg(test)]
mod tests;
