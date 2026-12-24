#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The washlet's proto JSON, against replies captured from a real `wash host` 2.7.0 (workload
//! API of wasmCloud 2.x `runtime.wasmcloud.dev/v2`): they must decode, and what is sent must match
//! what the host accepted.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use serde_json::Value;
use trogon_sandbox_wasmcloud_worker::WorkloadRenderInput;
use trogon_sandbox_wasmcloud_worker::washlet::{
    HostHeartbeat, Workload, WorkloadStartRequest, WorkloadStartResponse, WorkloadState, WorkloadStatusResponse,
    WorkloadStopResponse,
};

const START_OK: &str = include_str!("fixtures/washlet_start_ok.json");
const START_DUP: &str = include_str!("fixtures/washlet_start_dup.json");
const START_REQUEST: &str = include_str!("fixtures/washlet_start_request.json");
const STATUS_MISSING: &str = include_str!("fixtures/washlet_status_missing.json");
const STATUS_RUNNING: &str = include_str!("fixtures/washlet_status_running.json");
const STOP_OK: &str = include_str!("fixtures/washlet_stop_ok.json");
const STOP_MISSING: &str = include_str!("fixtures/washlet_stop_missing.json");
const HEARTBEAT: &str = include_str!("fixtures/washlet_heartbeat.json");

fn value(text: &str) -> Value {
    serde_json::from_str(text).expect("fixture is JSON")
}

#[test]
fn a_start_reply_decodes_to_running() {
    let reply: WorkloadStartResponse = serde_json::from_str(START_OK).expect("decodes");
    assert_eq!(reply.workload_status.workload_state, WorkloadState::Running);
    assert_eq!(reply.workload_status.workload_id, "p4-probe-1");
    assert_eq!(reply.workload_status.message, "Workload started successfully");
}

#[test]
fn a_duplicate_start_decodes_to_error() {
    let reply: WorkloadStartResponse = serde_json::from_str(START_DUP).expect("decodes");
    assert_eq!(reply.workload_status.workload_state, WorkloadState::Error);
    assert!(reply.workload_status.message.contains("already exists"));
}

#[test]
fn status_replies_decode() {
    let running: WorkloadStatusResponse = serde_json::from_str(STATUS_RUNNING).expect("decodes");
    assert_eq!(running.workload_status.workload_state, WorkloadState::Running);
    let missing: WorkloadStatusResponse = serde_json::from_str(STATUS_MISSING).expect("decodes");
    assert_eq!(missing.workload_status.workload_state, WorkloadState::NotFound);
}

#[test]
fn stop_replies_decode() {
    let stopped: WorkloadStopResponse = serde_json::from_str(STOP_OK).expect("decodes");
    assert_eq!(stopped.workload_status.workload_state, WorkloadState::Stopping);
    let missing: WorkloadStopResponse = serde_json::from_str(STOP_MISSING).expect("decodes");
    assert_eq!(missing.workload_status.workload_state, WorkloadState::NotFound);
}

#[test]
fn replies_round_trip_to_the_same_json() {
    for fixture in [START_OK, START_DUP] {
        let reply: WorkloadStartResponse = serde_json::from_str(fixture).expect("decodes");
        assert_eq!(serde_json::to_value(&reply).expect("encodes"), value(fixture));
    }
}

#[test]
fn the_start_request_the_host_accepted_round_trips() {
    let request: WorkloadStartRequest = serde_json::from_str(START_REQUEST).expect("decodes");
    assert_eq!(request.workload_id, "p4-probe-1");
    let component = &request.workload.wit_world.components[0];
    assert_eq!(component.local_resources.memory_limit_mb, 64);
    // Defaults (`poolSize: 0`, `allowedHosts: []`) are omitted on the way out, as proto3 JSON does.
    let again: WorkloadStartRequest =
        serde_json::from_value(serde_json::to_value(&request).expect("encodes")).expect("decodes");
    assert_eq!(again, request);
    assert!(!serde_json::to_string(&request).expect("encodes").contains("poolSize"));
}

#[test]
fn rendering_the_lease_inputs_gives_the_request_the_host_accepted() {
    let env = BTreeMap::from([("GUEST_VAR".to_string(), "x".to_string())]);
    let image = "oci.localhost:8200/apps/trogon-sandbox-p3a-hello:sha-a1a76235b8bd@sha256:0a14cd5193328a5eb74cfe830ee5e552fc5b7635b16f2f28c8730546988f18db";
    let workload = Workload::render(&WorkloadRenderInput {
        namespace: "p4ns",
        worker_id: "w1",
        lease_id: "p4-probe",
        attempt: "1",
        image,
        env: &env,
        run_token: "tok",
        ingress_domain: "localhost",
        allow_unsigned: true,
        memory_mib: NonZeroU32::new(64).expect("non-zero"),
        allowed_hosts: &[],
    });
    let accepted: WorkloadStartRequest = serde_json::from_str(START_REQUEST).expect("decodes");
    // The captured request carried only the worker annotation; rendering adds the lease and attempt.
    let mut rendered = workload;
    assert_eq!(rendered.annotations["trogon.sandbox/lease"], "p4-probe");
    assert_eq!(rendered.annotations["trogon.sandbox/attempt"], "1");
    rendered.annotations = accepted.workload.annotations.clone();
    // The name digests the lease and attempt, so the capture's own name is taken.
    rendered.name = accepted.workload.name.clone();
    rendered.wit_world.host_interfaces[0].config = accepted.workload.wit_world.host_interfaces[0].config.clone();
    assert_eq!(rendered, accepted.workload);
}

#[test]
fn a_heartbeat_decodes_with_its_host_group_and_u64_strings() {
    let beat: HostHeartbeat = serde_json::from_str(HEARTBEAT).expect("decodes");
    assert_eq!(beat.id, "00000000-0000-4000-8000-000000000001");
    assert_eq!(beat.host_group(), Some("p4"));
    assert_eq!(beat.version, "2.7.0");
    assert_eq!(beat.system_memory_total, 17_179_869_184);
    assert_eq!(beat.http_port, 18080);
    assert!(!beat.imports.is_empty());
}

#[test]
fn unknown_fields_and_enum_values_do_not_break_decoding() {
    let reply: WorkloadStatusResponse = serde_json::from_str(
        r#"{"workloadStatus":{"workloadId":"a","workloadState":"WORKLOAD_STATE_RUNNING","future":1}}"#,
    )
    .expect("decodes");
    assert_eq!(reply.workload_status.workload_state, WorkloadState::Running);
}
