use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum_server::tls_rustls::RustlsConfig;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use crate::{ControlDisk, ControlTlsError, control_disk_tls};

/// Guest init fetches its server identity once over the private boot channel.
pub async fn bootstrap_tls(address: SocketAddr) -> Result<RustlsConfig, ControlTlsError> {
    let mut stream = TcpStream::connect(address).await?;
    let mut bytes = vec![0; ControlDisk::SIZE];
    tokio::time::timeout(Duration::from_secs(10), stream.read_exact(&mut bytes))
        .await
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
    control_disk_tls(bytes.as_slice())
}

/// Each outbound TCP connection carries one worker-initiated TLS session.
pub async fn serve_reverse_control(address: SocketAddr, app: Router, tls: RustlsConfig, stop: CancellationToken) {
    let acceptor = TlsAcceptor::from(tls.get_inner());
    let mut slots = JoinSet::new();
    for _ in 0..4 {
        let app = app.clone();
        let acceptor = acceptor.clone();
        let cancel = stop.clone();
        slots.spawn(async move {
            loop {
                if let Ok(socket) = TcpStream::connect(address).await
                    && matches!(socket.peek(&mut [0]).await, Ok(1))
                    && let Ok(Ok(stream)) =
                        tokio::time::timeout(crate::constants::PRE_AUTH, acceptor.accept(socket)).await
                {
                    crate::serve::connection(
                        stream,
                        app.clone(),
                        cancel.clone(),
                        crate::constants::AUTHENTICATED_HEADER_TIMEOUT,
                    )
                    .await;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });
    }
    stop.cancelled().await;
    slots.shutdown().await;
}
