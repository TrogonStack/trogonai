use std::time::Duration;

use http::StatusCode;
use tokio::time::{Instant, timeout_at};

use crate::constants::{MAX_RUN_RESPONSE_BYTES, RUN_PATH, TOKEN_HEADER};
use crate::{InvokeError, RunOutcome};

const FIRST_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(1);

/// Calls the runner's `POST /run` through the host's ingress.
///
/// Retry rules, all inside one overall deadline:
/// Only connect errors are retried. Ingress provides no proof that a 404 or 503 preceded forwarding.
/// - A failure to connect also means nothing was sent: retry.
/// - Any other transport failure may have happened after the guest started: `Ambiguous`, never retried.
/// - When the deadline passes the in-flight request is dropped, which closes the connection and
///   cancels the run on the host. That is the only cancel Desktop honours.
#[derive(Debug, Clone)]
pub struct Invoker {
    client: reqwest::Client,
}

impl Invoker {
    pub fn new() -> Result<Self, InvokeError> {
        // Idle connections are never reused, so dropping a request really closes its connection.
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(InvokeError::Build)?;
        Ok(Self { client })
    }

    /// Runs the guest once. `ingress_url` is the base URL of the ingress, for example
    /// `http://127.0.0.1:8080`, and `host` is the workload's ingress host.
    pub async fn run(
        &self,
        ingress_url: &str,
        host: &str,
        token: &str,
        deadline: Duration,
    ) -> Result<RunOutcome, InvokeError> {
        self.run_with_retries(ingress_url, host, token, Instant::now() + deadline)
            .await
    }

    async fn run_with_retries(
        &self,
        ingress_url: &str,
        host: &str,
        token: &str,
        deadline: Instant,
    ) -> Result<RunOutcome, InvokeError> {
        let url = format!("{}{RUN_PATH}", ingress_url.trim_end_matches('/'));
        let mut backoff = FIRST_BACKOFF;
        loop {
            let request = self
                .client
                .post(&url)
                .header(http::header::HOST, host)
                .header(TOKEN_HEADER, token)
                .send();
            match timeout_at(deadline, request).await.map_err(|_| InvokeError::TimedOut)? {
                Err(e) if e.is_builder() => return Err(InvokeError::Build(e)),
                Err(e) if e.is_connect() => {}
                Err(e) => return Err(InvokeError::Ambiguous(e)),
                Ok(response) => match response.status() {
                    StatusCode::NOT_FOUND | StatusCode::SERVICE_UNAVAILABLE => {
                        return Err(InvokeError::AmbiguousStatus(response.status()));
                    }
                    StatusCode::OK => {
                        let bytes = timeout_at(deadline, read_bounded(response))
                            .await
                            .map_err(|_| InvokeError::TimedOut)??;
                        return RunOutcome::from_json(&bytes);
                    }
                    StatusCode::INTERNAL_SERVER_ERROR => return Err(InvokeError::GuestTrap),
                    StatusCode::FORBIDDEN => return Err(InvokeError::TokenRejected),
                    other => return Err(InvokeError::Rejected(other)),
                },
            }
            timeout_at(deadline, tokio::time::sleep(backoff))
                .await
                .map_err(|_| InvokeError::ConnectDeadline)?;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }
}

async fn read_bounded(mut response: reqwest::Response) -> Result<Vec<u8>, InvokeError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(InvokeError::Ambiguous)? {
        if body.len() + chunk.len() > MAX_RUN_RESPONSE_BYTES {
            return Err(InvokeError::TooLarge {
                limit: MAX_RUN_RESPONSE_BYTES,
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use axum::routing::post;

    use super::*;

    const OK_BODY: &str =
        r#"{"exit":"ok","stdout":"aGkK","stderr":"","stdout_truncated":false,"stderr_truncated":false}"#;

    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn sends_the_host_and_token_and_decodes_the_outcome() {
        let app = Router::new().route(
            "/run",
            post(|headers: HeaderMap| async move {
                if headers.get("host").and_then(|h| h.to_str().ok()) == Some("lease-a.localhost")
                    && headers.get("x-trogon-run-token").and_then(|h| h.to_str().ok()) == Some("tok")
                {
                    OK_BODY.into_response()
                } else {
                    axum::http::StatusCode::FORBIDDEN.into_response()
                }
            }),
        );
        let url = serve(app).await;
        let outcome = Invoker::new()
            .expect("client")
            .run(&url, "lease-a.localhost", "tok", Duration::from_secs(5))
            .await
            .expect("runs");
        assert_eq!(outcome.stdout, b"hi\n");
    }

    #[tokio::test]
    async fn does_not_retry_ingress_errors() {
        for status in [StatusCode::NOT_FOUND, StatusCode::SERVICE_UNAVAILABLE] {
            let hits = Arc::new(AtomicUsize::new(0));
            let app = Router::new().route(
                "/run",
                post({
                    let hits = hits.clone();
                    move || {
                        let hits = hits.clone();
                        async move {
                            if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                                status.into_response()
                            } else {
                                OK_BODY.into_response()
                            }
                        }
                    }
                }),
            );
            let url = serve(app).await;
            let result = Invoker::new()
                .expect("client")
                .run(&url, "h", "t", Duration::from_secs(2))
                .await;
            assert!(matches!(result, Err(InvokeError::AmbiguousStatus(actual)) if actual == status));
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn does_not_follow_redirects() {
        let app = Router::new()
            .route(
                "/run",
                post(|| async { (StatusCode::TEMPORARY_REDIRECT, [("location", "/forward")]) }),
            )
            .route("/forward", post(|| async { OK_BODY }));
        let url = serve(app).await;
        let result = Invoker::new()
            .expect("client")
            .run(&url, "h", "t", Duration::from_secs(2))
            .await;
        assert!(matches!(
            result,
            Err(InvokeError::Rejected(StatusCode::TEMPORARY_REDIRECT))
        ));
    }

    #[tokio::test]
    async fn a_500_is_a_guest_trap_and_is_not_retried() {
        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/run",
                post(|State(hits): State<Arc<AtomicUsize>>| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR
                }),
            )
            .with_state(hits.clone());
        let url = serve(app).await;
        let err = Invoker::new()
            .expect("client")
            .run(&url, "h", "t", Duration::from_secs(5))
            .await
            .expect_err("trap");
        assert!(matches!(err, InvokeError::GuestTrap));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_403_is_a_token_rejection() {
        let app = Router::new().route("/run", post(|| async { axum::http::StatusCode::FORBIDDEN }));
        let url = serve(app).await;
        let err = Invoker::new()
            .expect("client")
            .run(&url, "h", "t", Duration::from_secs(5))
            .await
            .expect_err("403");
        assert!(matches!(err, InvokeError::TokenRejected));
    }

    #[tokio::test]
    async fn another_status_is_rejected_with_its_code() {
        let app = Router::new().route("/run", post(|| async { axum::http::StatusCode::BAD_GATEWAY }));
        let url = serve(app).await;
        let err = Invoker::new()
            .expect("client")
            .run(&url, "h", "t", Duration::from_secs(5))
            .await
            .expect_err("502");
        assert!(matches!(err, InvokeError::Rejected(StatusCode::BAD_GATEWAY)));
    }

    #[tokio::test]
    async fn a_hanging_guest_times_out_and_the_connection_is_dropped() {
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
        let closed_tx = Arc::new(std::sync::Mutex::new(Some(closed_tx)));
        struct OnDrop(Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>);
        impl Drop for OnDrop {
            fn drop(&mut self) {
                if let Ok(mut slot) = self.0.lock()
                    && let Some(tx) = slot.take()
                {
                    let _ = tx.send(());
                }
            }
        }
        let app = Router::new().route(
            "/run",
            post(move || {
                let guard = OnDrop(closed_tx.clone());
                async move {
                    let _guard = guard;
                    std::future::pending::<()>().await;
                    axum::http::StatusCode::OK
                }
            }),
        );
        let url = serve(app).await;
        let err = Invoker::new()
            .expect("client")
            .run(&url, "h", "t", Duration::from_millis(300))
            .await
            .expect_err("times out");
        assert!(matches!(err, InvokeError::TimedOut));
        tokio::time::timeout(Duration::from_secs(5), closed_rx)
            .await
            .expect("the server saw the connection close")
            .expect("signal");
    }

    #[tokio::test]
    async fn a_connection_dropped_mid_request_is_ambiguous() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt as _;
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                drop(socket);
            }
        });
        let err = Invoker::new()
            .expect("client")
            .run(&format!("http://{addr}"), "h", "t", Duration::from_secs(5))
            .await
            .expect_err("ambiguous");
        assert!(matches!(err, InvokeError::Ambiguous(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_response_body_lost_after_headers_is_ambiguous() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = [0; 1024];
            assert!(socket.read(&mut request).await.expect("read") > 0);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
                .await
                .expect("write");
            socket.shutdown().await.expect("shutdown");
        });
        let result = Invoker::new()
            .expect("client")
            .run(&format!("http://{address}"), "h", "t", Duration::from_secs(2))
            .await;
        assert!(matches!(result, Err(InvokeError::Ambiguous(_))), "{result:?}");
    }

    #[tokio::test]
    async fn a_refused_connection_is_retried_until_the_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let err = Invoker::new()
            .expect("client")
            .run(&format!("http://{addr}"), "h", "t", Duration::from_millis(400))
            .await
            .expect_err("never up");
        assert!(matches!(err, InvokeError::ConnectDeadline));
    }
}
