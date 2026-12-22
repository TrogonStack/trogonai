use std::{sync::Arc, time::Duration};

use axum::body::Body;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};
use tonic::transport::Endpoint;
use tonic_health::pb::{
    health_check_response::ServingStatus::{NotServing, ServiceUnknown, Serving},
    health_client::HealthClient,
};

use super::*;

fn probe(service: &str) -> HealthCheckRequest {
    HealthCheckRequest {
        service: service.to_owned(),
    }
}

async fn status(listener: &RpcListener, path: &str) -> StatusCode {
    let request = axum::http::Request::get(path).body(Body::empty()).unwrap();
    listener.router().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn draining_withdraws_the_application_and_cannot_be_reversed() {
    let listener = RpcListener::default();
    let app = Router::new().fallback(async || StatusCode::UNAUTHORIZED);
    listener.publish(app.clone());
    assert_eq!(status(&listener, "/board").await, StatusCode::UNAUTHORIZED);
    assert_eq!(status(&listener, "/-/startup").await, StatusCode::NOT_FOUND);
    assert_eq!(status(&listener, "/-/readiness").await, StatusCode::OK);
    listener.drain();
    listener.publish(app);
    assert_eq!(status(&listener, "/-/readiness").await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(status(&listener, "/board").await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(status(&listener, "/-/liveness").await, StatusCode::OK);
}

#[tokio::test]
async fn http_and_grpc_report_one_lifecycle_on_the_same_port() {
    timeout(Duration::from_secs(10), exercise_listener()).await.unwrap();
}

async fn exercise_listener() {
    let listener = RpcListener::default();
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let origin = format!("http://{address}");
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(listener.clone().serve(socket, async move {
        stopped.await.unwrap();
    }));
    let channel = Endpoint::from_shared(origin).unwrap().connect().await.unwrap();
    let mut grpc = HealthClient::new(channel);
    let mut ready = grpc.watch(probe("")).await.unwrap().into_inner();
    let mut live = grpc.watch(probe("liveness")).await.unwrap().into_inner();
    assert_eq!(ready.message().await.unwrap().unwrap().status(), NotServing);
    assert_eq!(live.message().await.unwrap().unwrap().status(), Serving);
    for service in ["startup", "board"] {
        let error = grpc.check(probe(service)).await.unwrap_err();
        assert_eq!(error.code(), tonic::Code::NotFound);
        let mut watch = grpc.watch(probe(service)).await.unwrap().into_inner();
        assert_eq!(watch.message().await.unwrap().unwrap().status(), ServiceUnknown);
    }
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    for (readiness, expected) in [(StatusCode::SERVICE_UNAVAILABLE, NotServing), (StatusCode::OK, Serving)] {
        if expected == Serving {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            listener.publish(Router::new().route(
                "/request",
                get(move || async move {
                    entered.notify_one();
                    release.notified().await;
                    "completed"
                }),
            ));
            assert_eq!(ready.message().await.unwrap().unwrap().status(), Serving);
        }
        for (service, code, state) in [
            ("readiness", readiness, expected),
            ("liveness", StatusCode::OK, Serving),
        ] {
            let mut connection = TcpStream::connect(address).await.unwrap();
            let request = format!("GET /-/{service}?verbose HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
            connection.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            connection.read_to_string(&mut response).await.unwrap();
            assert!(response.starts_with(&format!("HTTP/1.1 {code}\r\n")));
            assert!(response.ends_with("\r\n\r\n"));
            assert_eq!(grpc.check(probe(service)).await.unwrap().into_inner().status(), state);
        }
        assert_eq!(grpc.check(probe("")).await.unwrap().into_inner().status(), expected);
    }
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(b"GET /request HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    entered.notified().await;
    stop.send(()).unwrap();
    assert_eq!(ready.message().await.unwrap().unwrap().status(), NotServing);
    assert!(ready.message().await.unwrap().is_none());
    assert!(live.message().await.unwrap().is_none());
    assert!(!server.is_finished());
    assert_eq!(status(&listener, "/-/readiness").await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(status(&listener, "/-/liveness").await, StatusCode::OK);
    release.notify_one();
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    assert!(response.ends_with("completed"));
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn shutdown_during_startup_cannot_publish_late_routes() {
    let listener = RpcListener::default();
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.clone().serve(socket, std::future::ready(())).await.unwrap();
    listener.publish(Router::new());
    assert_eq!(status(&listener, "/-/readiness").await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(status(&listener, "/-/liveness").await, StatusCode::OK);
}
