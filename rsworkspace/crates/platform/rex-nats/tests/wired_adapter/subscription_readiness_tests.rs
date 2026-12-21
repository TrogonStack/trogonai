//! Regression coverage for a redraw signal readiness race in `wired_adapter`.
//!
//! A NATS `flush` only writes the client's buffer to the socket. A publish
//! from another connection can reach the server before it reads the `SUB`
//! command, and the message is lost permanently. The proxy below holds the
//! subscriber's first `SUB` until it sees the extra `SUB` that
//! `confirm_subscribed` sends. The test publishes only after
//! `subscribe_confirmed` returns, so without that barrier the held `SUB` never
//! reaches the server and the publish is lost deterministically.

use std::time::Duration;

use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use trogon_nats::test_support::CoreTestServer;

use super::subscribe_confirmed;

const DELIVERY_BOUND: Duration = Duration::from_secs(5);

struct SubscriptionGateProxy {
    address: String,
    task: JoinHandle<()>,
}

impl SubscriptionGateProxy {
    async fn start(upstream: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let address = listener.local_addr().expect("proxy address").to_string();
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let upstream = upstream.clone();
                tokio::spawn(async move {
                    let server = TcpStream::connect(&upstream).await.expect("connect upstream");
                    let (client_read, mut client_write) = client.into_split();
                    let (mut server_read, server_write) = server.into_split();
                    let to_client = async move {
                        let _ = tokio::io::copy(&mut server_read, &mut client_write).await;
                    };
                    let to_server = forward_after_confirmation(client_read, server_write);
                    let _ = tokio::join!(to_client, to_server);
                });
            }
        });
        Self { address, task }
    }
}

impl Drop for SubscriptionGateProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Forwards client commands until the first `SUB`, then holds it and everything
/// after it until a second `SUB` arrives. A confirmed subscription sends the
/// second `SUB` on the same connection; a bare `subscribe` + `flush` does not.
async fn forward_after_confirmation(mut client: OwnedReadHalf, mut server: OwnedWriteHalf) -> std::io::Result<()> {
    let mut pending = Vec::new();
    let mut held = Vec::new();
    let mut held_first_sub = false;
    let mut buffer = [0_u8; 1024];
    loop {
        let read = client.read(&mut buffer).await?;
        if read == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&buffer[..read]);
        while let Some(newline) = pending.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=newline).collect();
            let is_sub = line.starts_with(b"SUB ");
            if !held_first_sub {
                if is_sub {
                    held_first_sub = true;
                    held.extend(line);
                } else {
                    server.write_all(&line).await?;
                }
                continue;
            }
            held.extend(line);
            if is_sub {
                server.write_all(&held).await?;
                if !pending.is_empty() {
                    server.write_all(&pending).await?;
                    pending.clear();
                }
                tokio::io::copy(&mut client, &mut server).await?;
                return Ok(());
            }
        }
    }
}

#[tokio::test]
async fn confirmed_subscription_receives_a_publish_after_the_subscribe_command_was_held() {
    let server = CoreTestServer::start().await;
    let proxy = SubscriptionGateProxy::start(server.address().to_owned()).await;
    let subscriber = async_nats::connect(format!("nats://{}", proxy.address))
        .await
        .expect("connect subscriber through proxy");
    let publisher = async_nats::connect(format!("nats://{}", server.address()))
        .await
        .expect("connect publisher");

    let mut subscription = timeout(DELIVERY_BOUND, subscribe_confirmed(&subscriber, "readiness.redraw"))
        .await
        .expect("subscription confirmation timed out");
    publisher
        .publish("readiness.redraw", "redraw".into())
        .await
        .expect("publish redraw");
    publisher.flush().await.expect("flush publisher");
    let delivered = timeout(DELIVERY_BOUND, subscription.next())
        .await
        .expect("a publish after the subscription was confirmed must be delivered")
        .expect("subscription message");
    assert_eq!(&delivered.payload[..], b"redraw");
}
