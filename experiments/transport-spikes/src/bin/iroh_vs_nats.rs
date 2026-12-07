//! Spike 3: the same 64-byte echo RPC, over
//!   (a) NATS request/reply through one embedded server,
//!   (b) NATS across a leaf -> hub hop (requester on the hub, responder on the leaf),
//!   (c) iroh: a direct QUIC connection between two endpoints, one bi-stream per request.
//!
//! Everything is on loopback, so this measures the stack, not the network. iroh runs with
//! relays and address lookup off, so nothing leaves the machine.

use std::{
    net::{Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use futures::StreamExt;
use iroh::{Endpoint, EndpointAddr, RelayMode, endpoint::presets};
use transport_spikes::{EmbeddedNats, ServerSpec, free_port, percentiles};

const N: usize = 3000;
const ALPN: &[u8] = b"trogon-spike/echo/0";

async fn nats_responder(c: async_nats::Client) -> Result<()> {
    let mut sub = c.subscribe("svc.echo").await?;
    let r = c.clone();
    tokio::spawn(async move {
        while let Some(m) = sub.next().await {
            if let Some(reply) = m.reply {
                let _ = r.publish(reply, m.payload).await;
            }
        }
    });
    c.flush().await?;
    Ok(())
}

async fn nats_bench(c: &async_nats::Client) -> Result<Vec<Duration>> {
    let payload = bytes::Bytes::from(vec![7u8; 64]);
    let mut v = Vec::with_capacity(N);
    for _ in 0..N {
        let t = Instant::now();
        c.request("svc.echo", payload.clone()).await?;
        v.push(t.elapsed());
    }
    Ok(v)
}

async fn iroh_bench() -> Result<(Duration, Vec<Duration>)> {
    let server = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;
    let port = server
        .bound_sockets()
        .into_iter()
        .find(|a| a.is_ipv4())
        .context("no ipv4 socket")?
        .port();
    let addr =
        EndpointAddr::new(server.id()).with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port)));

    let srv = server.clone();
    tokio::spawn(async move {
        while let Some(incoming) = srv.accept().await {
            tokio::spawn(async move {
                let Ok(conn) = incoming.await else { return };
                while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                    tokio::spawn(async move {
                        let _ = tokio::io::copy(&mut recv, &mut send).await;
                        let _ = send.finish();
                    });
                }
            });
        }
    });

    let client = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await?;
    let t = Instant::now();
    let conn = client.connect(addr, ALPN).await?;
    let handshake = t.elapsed();

    let payload = vec![7u8; 64];
    let mut v = Vec::with_capacity(N);
    for _ in 0..N {
        let t = Instant::now();
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&payload).await?;
        send.finish()?;
        let back = recv.read_to_end(1024).await?;
        debug_assert_eq!(back.len(), 64);
        v.push(t.elapsed());
    }
    conn.close(0u32.into(), b"done");
    client.close().await;
    server.close().await;
    Ok((handshake, v))
}

#[tokio::main]
async fn main() -> Result<()> {
    let tmp = tempfile::tempdir()?;

    // (a) one server
    let solo = EmbeddedNats::start(ServerSpec::new("solo", tmp.path())).await?;
    let t = Instant::now();
    let c = async_nats::connect(solo.url()).await?;
    let nats_connect = t.elapsed();
    nats_responder(c.clone()).await?;
    let a = nats_bench(&c).await?;

    // (b) leaf -> hub
    let mut hub = ServerSpec::new("hub", tmp.path());
    let lp = free_port();
    hub.leaf_listen = Some(lp);
    hub.domain = Some("hub".into());
    let mut leaf = ServerSpec::new("leaf", tmp.path());
    leaf.leaf_remote = Some(lp);
    leaf.domain = Some("leaf".into());
    let hub = EmbeddedNats::start(hub).await?;
    let leaf = EmbeddedNats::start(leaf).await?;
    nats_responder(async_nats::connect(leaf.url()).await?).await?;
    let hc = async_nats::connect(hub.url()).await?;
    while hc.request("svc.echo", "x".into()).await.is_err() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let b = nats_bench(&hc).await?;

    // (c) iroh
    let (handshake, c_) = iroh_bench().await?;

    println!("64-byte echo RPC, sequential, loopback:\n");
    println!("  NATS, 1 server        : {}", percentiles(a));
    println!("  NATS, leaf -> hub     : {}", percentiles(b));
    println!("  iroh, direct QUIC     : {}", percentiles(c_));
    println!("\n  setup: NATS connect {nats_connect:?} | iroh connect+handshake {handshake:?}");
    Ok(())
}
