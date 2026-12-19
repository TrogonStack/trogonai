//! A fake Docker API whose streamed response body stops arriving.

pub(crate) mod constants;

use bollard::{API_DEFAULT_VERSION, Docker};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A client, with a one-second idle deadline, of a daemon that answers one request with a `200` whose chunked body
/// carries `first` and never ends.
pub(crate) async fn stalled_docker(first: &'static str) -> Result<Docker, Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let mut request = Vec::new();
        let mut chunk = [0; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            request.extend_from_slice(chunk.get(..read).unwrap_or_default());
        }
        let reply = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n",
            first.len()
        );
        stream.write_all(reply.as_bytes()).await?;
        std::future::pending::<std::io::Result<()>>().await
    });
    Ok(Docker::connect_with_http(&endpoint, 1, API_DEFAULT_VERSION)?)
}
