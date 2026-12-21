#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `NatsHostControl` against a scripted NATS client: the subjects it addresses, the proto JSON it
//! sends, and how it reads the replies captured from a real washlet.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::time::Duration;

use async_nats::Message;
use serde_json::Value;
use trogon_nats::AdvancedMockNatsClient;
use trogon_sandbox_wasmcloud_worker::{
    HostControl, HostControlError, NatsHostControl, WorkloadOwnership, WorkloadRenderInput, WorkloadState,
};

const START_OK: &str = include_str!("fixtures/washlet_start_ok.json");
const START_DUP: &str = include_str!("fixtures/washlet_start_dup.json");
const STATUS_MISSING: &str = include_str!("fixtures/washlet_status_missing.json");
const STATUS_RUNNING: &str = include_str!("fixtures/washlet_status_running.json");
const STOP_OK: &str = include_str!("fixtures/washlet_stop_ok.json");
const STOP_MISSING: &str = include_str!("fixtures/washlet_stop_missing.json");
const HEARTBEAT: &str = include_str!("fixtures/washlet_heartbeat.json");

const HOST: &str = "00000000-0000-4000-8000-000000000001";

fn control(client: &AdvancedMockNatsClient) -> NatsHostControl<AdvancedMockNatsClient> {
    NatsHostControl::pinned(client.clone(), "w1", HOST).expect("a valid host id")
}

async fn apply(host: &NatsHostControl<AdvancedMockNatsClient>) -> Result<(), HostControlError> {
    let env = BTreeMap::new();
    let allowed = ["example.com".to_string()];
    host.apply(&WorkloadRenderInput {
        namespace: "ns",
        worker_id: "w1",
        lease_id: "l1",
        attempt: "1",
        image: "oci.localhost:8200/x/y:t@sha256:abc",
        env: &env,
        run_token: "tok",
        ingress_domain: "localhost",
        allow_unsigned: true,
        memory_mib: NonZeroU32::new(64).expect("non-zero"),
        allowed_hosts: &allowed,
    })
    .await
}

fn subject(verb: &str) -> String {
    format!("runtime.host.{HOST}.workload.{verb}")
}

fn heartbeat(id: &str, group: &str) -> Message {
    let payload = HEARTBEAT
        .replace(HOST, id)
        .replace(r#""hostgroup":"p4""#, &format!(r#""hostgroup":"{group}""#));
    Message {
        subject: format!("runtime.operator.heartbeat.{id}").into(),
        reply: None,
        payload: payload.into(),
        headers: None,
        status: None,
        description: None,
        length: 0,
    }
}

#[tokio::test]
async fn apply_starts_the_rendered_workload_under_a_worker_scoped_id() {
    let client = AdvancedMockNatsClient::new();
    client.set_response(&subject("start"), START_OK.into());
    let host = control(&client);

    apply(&host).await.expect("started");

    let sent: Value = serde_json::from_slice(&client.requested_payloads()[0]).expect("JSON");
    let name = sent["workload"]["name"].as_str().expect("name").to_string();
    assert_eq!(sent["workloadId"], format!("w1.ns.{name}"));
    assert_eq!(sent["workload"]["namespace"], "ns");
    assert_eq!(
        sent["workload"]["witWorld"]["components"][0]["localResources"]["memoryLimitMb"],
        64
    );
    assert_eq!(
        sent["workload"]["witWorld"]["components"][0]["localResources"]["allowedHosts"][0],
        "example.com"
    );
}

#[tokio::test]
async fn apply_reports_a_refused_start() {
    let client = AdvancedMockNatsClient::new();
    client.set_response(&subject("start"), START_DUP.into());
    let result = apply(&control(&client)).await;
    match result {
        Err(HostControlError::Refused { state, message }) => {
            assert_eq!(state, "WORKLOAD_STATE_ERROR");
            assert!(message.contains("already exists"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn apply_times_out_when_the_host_never_replies() {
    let client = AdvancedMockNatsClient::new();
    client.hang_next_request();
    let result = apply(&control(&client)).await;
    assert!(matches!(result, Err(HostControlError::Timeout)), "{result:?}");
}

#[tokio::test]
async fn a_nats_failure_is_typed_with_its_subject() {
    let client = AdvancedMockNatsClient::new();
    client.fail_next_request();
    let result = apply(&control(&client)).await;
    match result {
        Err(HostControlError::Nats { subject: s, .. }) => assert_eq!(s, subject("start")),
        other => panic!("expected Nats, got {other:?}"),
    }
}

#[tokio::test]
async fn get_maps_the_status_to_an_owned_entry() {
    let client = AdvancedMockNatsClient::new();
    client.set_response(&subject("status"), STATUS_RUNNING.into());
    let entry = control(&client).get("ns", "n").await.expect("status").expect("present");
    assert_eq!(entry.name, "n");
    assert_eq!(entry.ownership, WorkloadOwnership::ByConstruction);
    assert_eq!(entry.status.state, WorkloadState::Running);
    let sent: Value = serde_json::from_slice(&client.requested_payloads()[0]).expect("JSON");
    assert_eq!(sent["workloadId"], "w1.ns.n");
}

#[tokio::test]
async fn get_of_a_missing_workload_is_none() {
    let client = AdvancedMockNatsClient::new();
    client.set_response(&subject("status"), STATUS_MISSING.into());
    assert!(control(&client).get("ns", "n").await.expect("status").is_none());
}

#[tokio::test]
async fn delete_stops_and_tolerates_a_missing_workload() {
    let client = AdvancedMockNatsClient::new();
    client.set_response(&subject("stop"), STOP_OK.into());
    control(&client).delete("ns", "n").await.expect("stopped");
    client.set_response(&subject("stop"), STOP_MISSING.into());
    control(&client).delete("ns", "n").await.expect("already gone");
    let sent: Value = serde_json::from_slice(&client.requested_payloads()[0]).expect("JSON");
    assert_eq!(sent["workloadId"], "w1.ns.n");
}

#[tokio::test]
async fn list_is_unsupported_so_reconciliation_uses_the_ledger() {
    let client = AdvancedMockNatsClient::new();
    assert!(matches!(
        control(&client).list("ns").await,
        Err(HostControlError::ListUnsupported)
    ));
}

#[tokio::test]
async fn an_unsafe_host_id_is_refused() {
    let client = AdvancedMockNatsClient::new();
    let result = NatsHostControl::pinned(client, "w1", "a.b>");
    assert!(matches!(result, Err(HostControlError::InvalidSegment(_))));
}

#[tokio::test]
async fn a_group_places_on_the_host_that_sent_a_fresh_heartbeat() {
    let client = AdvancedMockNatsClient::new();
    let beats = client.inject_messages();
    let host = NatsHostControl::discovered(client.clone(), "w1", "p4", Duration::from_secs(30))
        .await
        .expect("subscribed");
    beats
        .unbounded_send(heartbeat("other-group", "elsewhere"))
        .expect("sent");
    beats.unbounded_send(heartbeat("host-a", "p4")).expect("sent");
    client.set_response("runtime.host.host-a.workload.start", START_OK.into());

    apply(&host).await.expect("started");

    assert_eq!(client.requested_payloads().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_group_with_no_fresh_heartbeat_is_a_typed_error() {
    let client = AdvancedMockNatsClient::new();
    let _beats = client.inject_messages();
    let host = NatsHostControl::discovered(client.clone(), "w1", "p4", Duration::from_secs(30))
        .await
        .expect("subscribed");
    let result = apply(&host).await;
    match result {
        Err(HostControlError::NoFreshHost { selection, window }) => {
            assert!(selection.contains("p4"));
            assert_eq!(window, Duration::from_secs(30));
        }
        other => panic!("expected NoFreshHost, got {other:?}"),
    }
}

#[tokio::test]
async fn durable_placement_survives_restart_and_a_newer_heartbeat() {
    let path = tempfile::tempdir().expect("placement directory");
    let first = AdvancedMockNatsClient::new();
    let beats = first.inject_messages();
    let control = NatsHostControl::discovered(first.clone(), "w1", "p4", Duration::from_secs(30))
        .await
        .expect("subscribed")
        .with_placement_directory(path.path().to_owned());
    beats.unbounded_send(heartbeat("host-a", "p4")).expect("sent");
    first.set_response("runtime.host.host-a.workload.start", START_OK.into());
    apply(&control).await.expect("started");
    drop(control);

    let second = AdvancedMockNatsClient::new();
    let beats = second.inject_messages();
    let restarted = NatsHostControl::discovered(second.clone(), "w1", "p4", Duration::from_secs(30))
        .await
        .expect("subscribed")
        .with_placement_directory(path.path().to_owned());
    beats.unbounded_send(heartbeat("host-b", "p4")).expect("sent");
    second.set_response("runtime.host.host-a.workload.status", STATUS_RUNNING.into());
    second.set_response("runtime.host.host-a.workload.stop", STOP_OK.into());
    let name = "lease-l1-a1";
    assert!(restarted.get("ns", name).await.expect("host a reached").is_some());
    restarted.delete("ns", name).await.expect("host a stopped");
    assert_eq!(second.requested_payloads().len(), 2);
}

#[tokio::test]
async fn status_without_placement_checks_all_fresh_hosts_and_treats_guessed_misses_as_unconfirmed() {
    let client = AdvancedMockNatsClient::new();
    let beats = client.inject_messages();
    let control = NatsHostControl::discovered(client.clone(), "w1", "p4", Duration::from_secs(30))
        .await
        .expect("subscribed");
    for host in ["host-a", "host-b"] {
        beats.unbounded_send(heartbeat(host, "p4")).expect("sent");
        client.set_response(&format!("runtime.host.{host}.workload.status"), STATUS_MISSING.into());
    }
    assert!(matches!(
        control.get("ns", "unknown").await,
        Err(HostControlError::UnknownPlacement(_))
    ));
    assert_eq!(client.requested_payloads().len(), 2);
    client.set_response("runtime.host.host-a.workload.status", STATUS_RUNNING.into());
    assert!(control.get("ns", "unknown").await.expect("status").is_some());
    assert_eq!(client.requested_payloads().len(), 4);
}
