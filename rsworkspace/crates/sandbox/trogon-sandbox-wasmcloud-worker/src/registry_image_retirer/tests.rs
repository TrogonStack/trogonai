use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode as AxumStatus, Uri};
use axum::routing::any;

use super::*;

type Calls = Arc<Mutex<Vec<String>>>;

async fn registry(delete_status: AxumStatus) -> (String, Calls) {
    let calls: Calls = Arc::default();
    let app = Router::new()
        .fallback(any(
            move |State(calls): State<Calls>, method: Method, uri: Uri, _h: HeaderMap| async move {
                calls.lock().expect("lock").push(format!("{method} {uri}"));
                let path = uri.path().to_string();
                if path.ends_with("/tags/list") {
                    if path.contains("/gone/") {
                        return (AxumStatus::NOT_FOUND, HeaderMap::new(), String::new());
                    }
                    return (
                        AxumStatus::OK,
                        HeaderMap::new(),
                        r#"{"name":"x","tags":["sha-1"]}"#.to_string(),
                    );
                }
                if method == Method::HEAD {
                    let mut headers = HeaderMap::new();
                    headers.insert("docker-content-digest", "sha256:abc".parse().expect("header"));
                    return (AxumStatus::OK, headers, String::new());
                }
                (delete_status, HeaderMap::new(), String::new())
            },
        ))
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await.ok() });
    (format!("127.0.0.1:{}", address.port()), calls)
}

#[tokio::test]
async fn deletes_each_manifest_of_the_repository() {
    let (address, calls) = registry(AxumStatus::ACCEPTED).await;
    let outcome = RegistryImageRetirer::new(address)
        .expect("client")
        .retire("p/lease-a")
        .await
        .expect("retires");
    assert_eq!(outcome, ImageRetireOutcome::Deleted(1));
    let calls = calls.lock().expect("lock");
    assert_eq!(
        calls.last().map(String::as_str),
        Some("DELETE /v2/p/lease-a/manifests/sha256:abc")
    );
}

#[tokio::test]
async fn a_registry_that_forbids_deletes_is_best_effort() {
    let (address, _) = registry(AxumStatus::METHOD_NOT_ALLOWED).await;
    let outcome = RegistryImageRetirer::new(address)
        .expect("client")
        .retire("p/lease-a")
        .await
        .expect("ok");
    assert_eq!(outcome, ImageRetireOutcome::DeleteUnsupported { tags: 1 });
}

#[tokio::test]
async fn a_repository_that_was_never_pushed_is_absent() {
    let (address, _) = registry(AxumStatus::ACCEPTED).await;
    let outcome = RegistryImageRetirer::new(address)
        .expect("client")
        .retire("gone/x")
        .await
        .expect("ok");
    assert_eq!(outcome, ImageRetireOutcome::Absent);
}
