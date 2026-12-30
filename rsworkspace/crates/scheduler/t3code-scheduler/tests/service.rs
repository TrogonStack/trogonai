#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use trogon_nats::test_support::JetStreamTestServer;

#[path = "service/postgres_tests.rs"]
mod postgres_tests;
#[path = "service/verified_tests.rs"]
mod verified_tests;

const LIST: &str = "t3code.scheduler.v1.agent.alice.ScheduleQueryService.ListSchedules";
const DECIDE: &str = "t3code.scheduler.v1.agent.alice.DeciderService.Decide";

fn command(server: &JetStreamTestServer) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_t3code-scheduler"));
    command
        .env_clear()
        .env("NATS_URL", server.address())
        .env("NATS_TLS_DISABLED", "true")
        .kill_on_drop(true);
    command
}

fn launch(server: &JetStreamTestServer) -> Child {
    command(server).spawn().unwrap()
}

async fn ready(server: &JetStreamTestServer) -> Child {
    let mut service = launch(server);
    wait_ready(server, &mut service).await;
    service
}

async fn wait_ready(server: &JetStreamTestServer, service: &mut Child) {
    let client = server.client().await;
    timeout(Duration::from_secs(20), async {
        loop {
            if let Some(exit) = service.try_wait().unwrap() {
                panic!("scheduler stopped before serving owner queries: {exit}");
            }
            let mut headers = async_nats::HeaderMap::new();
            headers.insert("Content-Type", "application/protobuf");
            if let Ok(reply) = client.request_with_headers(LIST, headers, Default::default()).await {
                let headers = reply.headers.unwrap();
                assert!(headers.get("Nats-Service-Error-Code").is_none(), "{headers:?}");
                assert_eq!(headers.get("Content-Type").unwrap().as_str(), "application/protobuf");
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("scheduler did not serve owner queries");
}

#[tokio::test]
async fn only_one_service_owns_the_store_and_serves_both_endpoints() {
    let server = JetStreamTestServer::start().await;
    let mut first = ready(&server).await;
    let client = server.client().await;
    let reply = client.request(DECIDE, vec![0xff].into()).await.unwrap();
    assert_eq!(
        reply.headers.unwrap().get("Nats-Service-Error-Code").unwrap().as_str(),
        "3"
    );
    let js = server.jetstream().await;
    let stream = js.get_stream("T3CODE_DUE").await.unwrap();
    assert_eq!(stream.cached_info().config.subjects, ["t3code.due.v1.*.*.*"]);
    assert!(stream.cached_info().config.allow_message_ttl);
    let mut second = launch(&server);
    let exit = timeout(Duration::from_secs(10), second.wait()).await.unwrap().unwrap();
    assert!(!exit.success());
    assert!(first.try_wait().unwrap().is_none());

    let owners = js.get_key_value("T3CODE_SCHEDULER_LEASE").await.unwrap();
    let initial = owners.entry("active").await.unwrap().unwrap();
    timeout(Duration::from_secs(12), async {
        loop {
            let current = owners.entry("active").await.unwrap().unwrap();
            assert_eq!(current.value, initial.value);
            if current.revision > initial.revision {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("active scheduler did not renew its lease");
    owners.put("active", "successor".into()).await.unwrap();
    let lost = timeout(Duration::from_secs(12), first.wait()).await.unwrap().unwrap();
    assert!(!lost.success());
    assert_eq!(owners.get("active").await.unwrap().unwrap().as_ref(), b"successor");
}

#[tokio::test]
async fn incompatible_target_stream_stops_startup_and_releases_the_lease() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    js.create_stream(async_nats::jetstream::stream::Config {
        name: "T3CODE_DUE".into(),
        subjects: vec!["t3code.due.v1.*.*.*".into()],
        allow_message_ttl: false,
        ..Default::default()
    })
    .await
    .unwrap();
    let mut service = launch(&server);
    let exit = timeout(Duration::from_secs(15), service.wait()).await.unwrap().unwrap();
    assert!(!exit.success());
    let owners = js.get_key_value("T3CODE_SCHEDULER_LEASE").await.unwrap();
    assert!(owners.get("active").await.unwrap().is_none());
    assert!(js.get_stream("SCHEDULER_EVENTS").await.is_err());
}

#[tokio::test]
#[ignore = "requires Node and the installed TypeScript workspace"]
async fn node_client_receives_an_identifiable_delivery() {
    let server = JetStreamTestServer::start().await;
    let _service = ready(&server).await;
    assert_delivery(&server).await;
}

async fn assert_delivery(server: &JetStreamTestServer) -> trogon_scheduler::commands::domain::ScheduleId {
    let status = timeout(
        Duration::from_secs(45),
        Command::new("node")
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../.."))
            .arg("tsworkspace/packages/proto/test/scheduler.e2e.mjs")
            .env("NATS_URL", server.address())
            .env("SCHEDULER_PREFIX", "t3code.scheduler.v1")
            .env("SCHEDULER_PRINCIPAL_KIND", "agent")
            .env("SCHEDULER_PRINCIPAL_ID", "alice")
            .env("SCHEDULER_TARGET", "t3code.due.v1.agent.alice.task1")
            .kill_on_drop(true)
            .status(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(status.success());
    let stream = server.jetstream().await.get_stream("T3CODE_DUE").await.unwrap();
    let message = stream
        .get_last_raw_message_by_subject("t3code.due.v1.agent.alice.task1")
        .await
        .unwrap();
    assert_eq!(
        message
            .headers
            .get("Trogon-Schedule-Occurrence-Sequence")
            .unwrap()
            .as_str(),
        "1"
    );
    message
        .headers
        .get("Trogon-Schedule-Id")
        .unwrap()
        .as_str()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn missing_verified_route_never_starts_the_native_service() {
    let server = JetStreamTestServer::start().await;
    let status = timeout(
        Duration::from_secs(10),
        command(&server)
            .args(["--verified-route", "missing-verified-route.json"])
            .status(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!status.success());
    assert!(server.jetstream().await.get_stream("SCHEDULER_EVENTS").await.is_err());
}
