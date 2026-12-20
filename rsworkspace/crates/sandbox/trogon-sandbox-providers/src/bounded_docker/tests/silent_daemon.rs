//! A fake Docker API that accepts requests and never finishes replying.

use std::time::Duration;

use bollard::{API_DEFAULT_VERSION, Docker};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

/// A daemon that answers every request with `status` and the first byte of a chunked body, then nothing.
pub(super) struct SilentDaemon {
    /// A client with a one-second timeout.
    pub(super) docker: Docker,
    _socket_dir: TempDir,
}

impl SilentDaemon {
    pub(super) fn start(status: &'static str) -> Result<Self, Box<dyn std::error::Error>> {
        Self::replying(Some(status))
    }

    /// A daemon that reads every request and sends nothing back.
    pub(super) fn mute() -> Result<Self, Box<dyn std::error::Error>> {
        Self::replying(None)
    }

    fn replying(status: Option<&'static str>) -> Result<Self, Box<dyn std::error::Error>> {
        let socket_dir = tempfile::tempdir()?;
        let socket = socket_dir.path().join("docker.sock");
        let listener = UnixListener::bind(&socket)?;
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(stall(stream, status));
            }
        });
        let path = socket.to_str().ok_or("the socket path is not UTF-8")?;
        let mut docker = Docker::connect_with_unix(path, 1, API_DEFAULT_VERSION)?;
        docker.set_timeout(Duration::from_secs(1));
        Ok(Self {
            docker,
            _socket_dir: socket_dir,
        })
    }
}

/// Reads the request head, starts a reply if given a status, and holds the connection open.
async fn stall(mut stream: UnixStream, status: Option<&str>) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut chunk = [0; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        request.extend_from_slice(chunk.get(..read).unwrap_or_default());
    }
    if let Some(status) = status {
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{{\r\n"
        );
        stream.write_all(reply.as_bytes()).await?;
    }
    std::future::pending().await
}
