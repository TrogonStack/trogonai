#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;

fn route(port: u16, expires_at: u64) -> Value {
    json!({
        "port": port,
        "root": "/run/verified",
        "pin": {
            "project": "scheduler",
            "incarnation": "journal",
            "position": 13,
            "generation": 2,
            "artifact": "a".repeat(64),
            "deployment": "b".repeat(64),
            "expires_at": expires_at,
        }
    })
}

fn replace(path: &Path, value: &Value) {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec(value).unwrap()).unwrap();
    fs::rename(tmp, path).unwrap();
}

#[test]
fn only_the_expiry_can_advance_without_restarting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("route.json");
    let initial = route(9153, 900);
    replace(&path, &initial);
    let config = Configuration::read(&path).unwrap();
    assert!(config.renewal(&path).is_ok());
    let renewed = route(9153, 1200);
    replace(&path, &renewed);
    let config = config.renewal(&path).unwrap();
    assert_eq!(config.pin.expires_at, 1200);
    for (field, value) in [
        ("/port", json!(9154)),
        ("/root", json!("/run/verified/.")),
        ("/pin/project", json!("different")),
        ("/pin/incarnation", json!("other")),
        ("/pin/position", json!(14)),
        ("/pin/generation", json!(3)),
        ("/pin/artifact", json!("c".repeat(64))),
        ("/pin/deployment", json!("d".repeat(64))),
        ("/pin/expires_at", json!(1199)),
    ] {
        let mut changed = renewed.clone();
        *changed.pointer_mut(field).unwrap() = value;
        replace(&path, &changed);
        assert!(config.renewal(&path).is_err(), "{field}");
    }
    fs::write(&path, b"{").unwrap();
    assert!(config.renewal(&path).is_err());
    fs::remove_file(&path).unwrap();
    assert!(config.renewal(&path).is_err());
}

#[tokio::test]
async fn renewal_during_an_authorization_is_checked_before_admission_and_denial_is_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("route.json");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let expiry = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 60;
    replace(&path, &route(port, expiry));
    let guard = Guard::new(&path, Configuration::read(&path).unwrap()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let requests = calls.clone();
    let app = Router::new().route(
        "/api/scheduler/route",
        post(move |Json(pin): Json<Value>| {
            let calls = requests.clone();
            let path = path.clone();
            async move {
                match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        assert_eq!(pin, route(port, expiry)["pin"]);
                        replace(&path, &route(port, expiry + 60));
                        StatusCode::NO_CONTENT
                    }
                    1 => {
                        assert_eq!(pin, route(port, expiry + 60)["pin"]);
                        StatusCode::NO_CONTENT
                    }
                    _ => StatusCode::CONFLICT,
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    assert!(guard.check().await.unwrap() > Duration::from_secs(60));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(guard.check().await.is_err());
    assert!(guard.check().await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    server.abort();
}

#[tokio::test]
async fn expired_authority_cannot_be_revived_and_missing_authority_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("route.json");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    replace(&path, &route(port, 1));
    let expired = Guard::new(&path, Configuration::read(&path).unwrap()).unwrap();
    replace(&path, &route(port, u64::MAX));
    assert_eq!(
        expired.check().await.unwrap_err().to_string(),
        "Scheduler route expired"
    );
    let unavailable = Guard::new(&path, Configuration::read(&path).unwrap()).unwrap();
    assert!(unavailable.check().await.unwrap_err().is::<reqwest::Error>());
}
