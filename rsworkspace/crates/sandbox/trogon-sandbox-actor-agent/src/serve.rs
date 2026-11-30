use std::fmt::Debug;
use std::time::Duration;

use axum::Router;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

pub(crate) const PRE_AUTH: Duration = Duration::from_secs(2);
pub(crate) const AUTHENTICATED_HEADER_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONNECTIONS: usize = 64;
const SHUTDOWN: Duration = Duration::from_secs(5);

/// Serves `app` on `listener` until `cancel` fires, then lets in-flight requests finish.
pub async fn serve<L>(listener: L, app: Router, cancel: CancellationToken) -> std::io::Result<()>
where
    L: axum::serve::Listener,
    L::Addr: Debug,
{
    connections(listener, app, None, cancel).await;
    Ok(())
}

pub(crate) async fn connections<L: axum::serve::Listener>(
    mut listener: L,
    app: Router,
    tls: Option<TlsAcceptor>,
    stop: CancellationToken,
) {
    let mut active = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            _ = active.join_next(), if !active.is_empty() => {},
            (socket, _) = listener.accept(), if active.len() < MAX_CONNECTIONS => {
                let tls = tls.clone();
                let app = app.clone();
                let stop = stop.clone();
                active.spawn(async move {
                    match tls {
                        Some(tls) => {
                            if let Ok(Ok(stream)) = tokio::time::timeout(PRE_AUTH,tls.accept(socket)).await {
                                connection(stream, app, stop, AUTHENTICATED_HEADER_TIMEOUT).await;
                            }
                        }
                        None => connection(socket, app, stop, PRE_AUTH).await,
                    }
                });
            }
        }
    }
    if tokio::time::timeout(SHUTDOWN, async { while active.join_next().await.is_some() {} })
        .await
        .is_err()
    {
        active.shutdown().await;
    }
}

pub(crate) async fn connection<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    stream: S,
    app: Router,
    stop: CancellationToken,
    header_timeout: Duration,
) {
    let mut http = hyper::server::conn::http1::Builder::new();
    http.timer(TokioTimer::new()).header_read_timeout(header_timeout);
    let connection = http
        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(app))
        .with_upgrades();
    tokio::pin!(connection);
    tokio::select! {
        _ = &mut connection => {},
        () = stop.cancelled() => {
            connection.as_mut().graceful_shutdown();
            let _ = tokio::time::timeout(SHUTDOWN, connection).await;
        }
    }
}

/// Serves `app` on an `AF_VSOCK` port, any CID. Used inside Firecracker guests, where the host reaches the agent
/// through the hybrid vsock Unix socket.
#[cfg(target_os = "linux")]
pub async fn serve_vsock(port: u32, app: Router, cancel: CancellationToken) -> std::io::Result<()> {
    let bound = tokio_vsock::VsockListener::bind(tokio_vsock::VsockAddr::new(tokio_vsock::VMADDR_CID_ANY, port));
    serve_bound(bound, app, cancel).await
}

/// Serves on a listener that may have failed to bind, reporting the bind failure as the result.
#[cfg(any(target_os = "linux", test))]
async fn serve_bound<L>(bound: std::io::Result<L>, app: Router, cancel: CancellationToken) -> std::io::Result<()>
where
    L: axum::serve::Listener,
    L::Addr: Debug,
{
    serve(bound?, app, cancel).await
}

/// Vsock exists only on Linux, so anywhere else the request is refused rather than silently served over TCP.
#[cfg(not(target_os = "linux"))]
pub async fn serve_vsock(_port: u32, _app: Router, _cancel: CancellationToken) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "vsock listening is only supported on Linux",
    ))
}

#[cfg(test)]
mod tests;
