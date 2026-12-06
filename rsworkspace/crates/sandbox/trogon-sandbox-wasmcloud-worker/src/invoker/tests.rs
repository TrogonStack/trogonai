use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::post;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

const OK_BODY: &str = r#"{"exit":"ok","stdout":"aGkK","stderr":"","stdout_truncated":false,"stderr_truncated":false}"#;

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
