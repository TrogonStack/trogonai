use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::watch, time::timeout};
use trogon_decider_runtime::{ReadFrom, ReadStreamRequest, StreamRead};
use trogon_nats::test_support::JetStreamTestServer;

use super::{assert_delivery, command, wait_ready};

const REQUIRED: &str = "TROGON_SCHEDULER_REQUIRE_VERIFIED_ROUTE";
const READY: &str = "TROGON_SCHEDULER_READY_FILE";

#[tokio::test]
async fn protected_or_misconfigured_scheduler_never_falls_back_to_native() {
    let server = JetStreamTestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    for setting in ["true", "1", "", "tru"] {
        fs::write(&ready, b"ready\n").unwrap();
        let exit = timeout(
            Duration::from_secs(10),
            command(&server).env(REQUIRED, setting).env(READY, &ready).status(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!exit.success());
        assert!(!ready.exists());
    }
    let js = server.jetstream().await;
    assert!(js.get_key_value("T3CODE_SCHEDULER_LEASE").await.is_err());
    assert!(js.get_stream("SCHEDULER_EVENTS").await.is_err());
}

#[tokio::test]
#[ignore = "requires artifacts:wasm-components, Node and the installed TypeScript workspace"]
async fn verified_service_renews_then_withdraws_readiness_and_releases_its_lease_on_denial() {
    let server = JetStreamTestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let ready = root.join("ready");
    let route = root.join("route.json");
    let component =
        fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dist/decider/schedules.wasm")).unwrap();
    let digest = hex::encode(Sha256::digest(&component));
    fs::create_dir(root.join("scheduler")).unwrap();
    fs::write(root.join("scheduler").join(format!("{digest}.wasm")), component).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let withheld = Arc::new(AtomicBool::new(false));
    let revoked = withheld.clone();
    let (requests, mut observed) = watch::channel(0);
    let app = Router::new().route(
        "/api/scheduler/route",
        post(move |headers: HeaderMap, Json(pin): Json<Value>| {
            let requests = requests.clone();
            let revoked = revoked.clone();
            async move {
                assert_eq!(headers["origin"], format!("http://127.0.0.1:{port}"));
                assert_eq!(headers["x-verification-action"], "review");
                requests.send_replace(pin["expires_at"].as_u64().unwrap());
                if revoked.load(Ordering::SeqCst) {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::NO_CONTENT
                }
            }
        }),
    );
    let sidecar = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let publish = |expires_at: u64| {
        let config = json!({
            "port": port,
            "root": root,
            "pin": {
                "project": "scheduler",
                "incarnation": "journal",
                "position": 13,
                "generation": 2,
                "artifact": digest,
                "deployment": "b".repeat(64),
                "expires_at": expires_at,
            }
        });
        let tmp = root.join("route.tmp");
        fs::write(&tmp, serde_json::to_vec(&config).unwrap()).unwrap();
        fs::rename(tmp, &route).unwrap();
    };
    let expiry = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 60;
    publish(expiry);
    let mut service = command(&server)
        .env(REQUIRED, "true")
        .env(READY, &ready)
        .arg("--verified-route")
        .arg(&route)
        .spawn()
        .unwrap();
    wait_ready(&server, &mut service).await;
    assert_eq!(fs::read(&ready).unwrap(), b"ready\n");
    assert_eq!(*observed.borrow(), expiry);
    let owners = server
        .jetstream()
        .await
        .get_key_value("T3CODE_SCHEDULER_LEASE")
        .await
        .unwrap();
    let owner = owners.get("active").await.unwrap().unwrap();

    publish(expiry + 60);
    timeout(Duration::from_secs(10), observed.wait_for(|n| *n == expiry + 60))
        .await
        .unwrap()
        .unwrap();
    wait_ready(&server, &mut service).await;
    assert_eq!(owners.get("active").await.unwrap().unwrap(), owner);
    assert!(ready.exists());

    let schedule_id = assert_delivery(&server).await;
    withheld.store(true, Ordering::SeqCst);
    let exit = timeout(Duration::from_secs(12), service.wait()).await.unwrap().unwrap();
    assert!(!exit.success());
    assert!(!ready.exists());
    assert!(owners.get("active").await.unwrap().is_none());
    sidecar.abort();

    let store = trogon_scheduler::connect_store(server.client().await).await.unwrap();
    let history = store
        .event_store
        .read_stream(ReadStreamRequest {
            stream_id: &schedule_id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    assert_eq!(
        history.events[0].event.headers.get_str("scheduler-wasm-sha256"),
        Some(digest.as_str())
    );
}
