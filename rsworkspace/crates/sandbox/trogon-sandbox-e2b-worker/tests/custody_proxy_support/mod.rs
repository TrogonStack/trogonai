//! Stands between a worker and its NATS server, and loses exactly the custody writes a test chooses.

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::native_command_support::Boxed;

/// What becomes of the bytes a worker sends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    Deliver,
    /// They never arrive, and the connection breaks.
    Lose,
    /// They arrive, and the connection breaks before their reply.
    LoseReply,
}

type Decide = dyn Fn(&str) -> Delivery + Send + Sync;

pub struct CustodyProxy {
    address: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl CustodyProxy {
    /// Forwards every connection to `server`. `decide` sees the bytes of each write on the way there.
    pub async fn start(
        server: String,
        decide: impl Fn(&str) -> Delivery + Send + Sync + 'static,
    ) -> Result<Self, Boxed> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let decide: Arc<Decide> = Arc::new(decide);
        let task = tokio::spawn(async move {
            while let Ok((worker, _)) = listener.accept().await {
                let (server, decide) = (server.clone(), decide.clone());
                tokio::spawn(async move {
                    // An error only ends this connection; the worker then connects again.
                    let _ = forward(worker, &server, &*decide).await;
                });
            }
        });
        Ok(Self { address, task })
    }

    pub async fn client(&self) -> Result<async_nats::Client, Boxed> {
        Ok(async_nats::ConnectOptions::new()
            .ignore_discovered_servers()
            .connect(self.address.to_string())
            .await?)
    }
}

impl Drop for CustodyProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn forward(mut worker: TcpStream, server: &str, decide: &Decide) -> std::io::Result<()> {
    let mut server = TcpStream::connect(server).await?;
    let (mut sent, mut received) = (vec![0; 64 * 1024], vec![0; 64 * 1024]);
    loop {
        tokio::select! {
            count = worker.read(&mut sent) => {
                let bytes = match count? {
                    0 => return Ok(()),
                    count => &sent[..count],
                };
                let delivery = decide(&String::from_utf8_lossy(bytes));
                if delivery == Delivery::Lose {
                    return Ok(());
                }
                server.write_all(bytes).await?;
                if delivery == Delivery::LoseReply {
                    let _reply_bytes = server.read(&mut received).await?;
                    return Ok(());
                }
            }
            count = server.read(&mut received) => {
                match count? {
                    0 => return Ok(()),
                    count => worker.write_all(&received[..count]).await?,
                }
            }
        }
    }
}
