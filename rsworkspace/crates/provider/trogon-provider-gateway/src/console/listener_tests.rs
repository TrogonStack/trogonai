use std::time::Duration;

use axum::{Router, http::StatusCode};
use tokio::{net::TcpListener, sync::oneshot, time::timeout};

use super::serve_console;

#[tokio::test]
async fn relay_probes_do_not_require_a_working_identity_provider() {
    timeout(Duration::from_secs(10), async {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let get = |path: &str| http.get(format!("http://{address}{path}")).send();
        let (initialized, setup) = oneshot::channel();
        let (stop, shutdown) = oneshot::channel();
        let server = tokio::spawn(serve_console(
            socket,
            async move {
                setup.await.unwrap();
                Ok(Router::new().fallback(async || StatusCode::UNAUTHORIZED))
            },
            async move {
                shutdown.await.unwrap();
            },
        ));
        for (path, expected) in [
            ("/-/liveness", StatusCode::OK),
            ("/-/readiness", StatusCode::SERVICE_UNAVAILABLE),
            ("/auth/session", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let response = get(path).await.unwrap();
            assert_eq!(response.status(), expected);
            assert!(response.bytes().await.unwrap().is_empty());
        }
        initialized.send(()).unwrap();
        loop {
            let status = get("/-/readiness").await.unwrap().status();
            if status == StatusCode::OK {
                break;
            }
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        }
        assert_eq!(get("/auth/session").await.unwrap().status(), StatusCode::UNAUTHORIZED);
        stop.send(()).unwrap();
        server.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}
