//! Provider component contract regression tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

const PROVIDER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-provider-0.1.0/provider.wit"
));
const ADMISSION: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-provider-0.1.0/provider-admission.wit"
));
const HOST_PROVIDER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-provider-0.1.0/host-provider.wit"
));
const TYPES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-provider-0.1.0/types.wit"
));
const ACTIVE_WORLDS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/worlds.wit"));

#[test]
fn provider_stream_preserves_start_and_item_failures() {
    assert!(PROVIDER.contains("gate: own<admission>"));
    assert!(PROVIDER.contains("stream<result<stream-event, provider-error>>"));
    assert!(PROVIDER.contains("result<stream<result<stream-event, provider-error>>, provider-error>"));
}

#[test]
fn provider_admission_is_host_owned_and_exactly_once() {
    assert!(ADMISSION.contains("resource admission"));
    assert!(ADMISSION.contains("already-admitted"));
    assert!(ADMISSION.contains("cancelled"));
    assert!(ADMISSION.contains("stale"));
    assert!(ADMISSION.contains("admit: async func()"));
}

#[test]
fn provider_values_retain_runtime_invariants() {
    for field in [
        "provenance: tool-provenance",
        "provisional-id: option<string>",
        "provider-replay: option<provider-replay>",
        "billing: option<billing>",
        "provider-result-fault: option<provider-result-fault>",
        "provider-failure-cause: option<provider-failure-cause>",
        "provider-state-json: option<string>",
    ] {
        assert!(TYPES.contains(field), "missing provider field: {field}");
    }
}

#[test]
fn provider_service_surface_stays_turn_scoped() {
    assert!(PROVIDER.contains("models: async func()"));
    assert!(PROVIDER.contains("stream-turn: async func("));
    for service in ["credits:", "usage:", "permission-review:", "generate-title:"] {
        assert!(!PROVIDER.contains(service), "unexpected provider service: {service}");
    }
}

#[test]
fn active_host_provider_keeps_secrets_and_authority_host_side() {
    assert!(HOST_PROVIDER.contains("stream-turn: async func(request: turn-request)"));
    assert!(
        HOST_PROVIDER.contains("stream<result<stream-event, provider-error>>"),
        "midstream failures must remain typed"
    );
    let callable_surface = HOST_PROVIDER
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("models:") || line.starts_with("stream-turn:")
        })
        .collect::<Vec<_>>()
        .join("\n");
    for forbidden in [
        "credential",
        "oauth",
        "token",
        "authorization",
        "own<admission>",
        "borrow<admission>",
    ] {
        assert!(
            !callable_surface.contains(forbidden),
            "host provider leaked host-owned field: {forbidden}"
        );
    }
}

#[test]
fn active_guest_worlds_import_the_host_provider() {
    let core = ACTIVE_WORLDS
        .split_once("world core")
        .expect("core world")
        .1
        .split_once("world terminal")
        .expect("terminal follows core")
        .0;
    let terminal = ACTIVE_WORLDS.split_once("world terminal").expect("terminal world").1;
    assert!(core.contains("trogonai-provider/host-provider"));
    assert!(terminal.contains("trogonai-provider/host-provider"));
}
