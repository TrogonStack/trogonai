use std::time::Duration;

use axum::{Router, http::StatusCode};
use tokio::{net::TcpListener, sync::oneshot, time::timeout};

use super::{authentication::restrict_proxy_peers, serve_console};
use trogon_oidc::TrustedProxyNetworks;

#[tokio::test]
async fn trusted_proxy_uses_the_socket_peer_even_with_forwarded_headers() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let protected = |network| {
        restrict_proxy_peers(
            Router::new().fallback(async || StatusCode::NO_CONTENT),
            TrustedProxyNetworks::try_new([network]).unwrap(),
        )
    };
    let app = Router::new()
        .nest("/local", protected("127.0.0.1/32"))
        .nest("/other", protected("192.0.2.1/32"));
    let (stop, shutdown) = oneshot::channel();
    let server = tokio::spawn(serve_console(socket, async { Ok(app) }, async move {
        shutdown.await.unwrap();
    }));
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    for (path, expected) in [("local", StatusCode::NO_CONTENT), ("other", StatusCode::FORBIDDEN)] {
        let response = http
            .get(format!("http://{address}/{path}/auth/session"))
            .header("x-forwarded-for", "192.0.2.1")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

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
