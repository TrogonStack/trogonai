//! MCP component boundary regression tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

const TYPES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-mcp-0.2.0/types.wit"
));
const CLIENT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-mcp-0.2.0/client.wit"
));
const SERVER: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-mcp-0.2.0/server-next.wit"
));
const MCP_WORLDS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-mcp-0.2.0/worlds.wit"
));
const ACTIVE_WORLDS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/worlds.wit"));

#[test]
fn rich_content_is_a_closed_typed_sum() {
    for shape in [
        "text(string)",
        "image(binary-content)",
        "audio(binary-content)",
        "resource-link(resource-link)",
        "embedded(embedded-resource)",
    ] {
        assert!(TYPES.contains(shape), "missing content shape: {shape}");
    }
    assert!(TYPES.contains("content: list<content>"));
    assert!(!TYPES.contains("text: option<string>"));
    assert!(!TYPES.contains("image: option<image-content>"));
}

#[test]
fn capabilities_cover_list_changes_and_resource_subscriptions() {
    for capability in [
        "tools-list-changed: bool",
        "resources-list-changed: bool",
        "prompts-list-changed: bool",
        "resources-subscribe: bool",
    ] {
        assert!(TYPES.contains(capability), "missing capability: {capability}");
    }
    assert!(SERVER.contains("subscribe: async func("));
    assert!(SERVER.contains("own<subscription-context>"));
}

#[test]
fn configured_client_broker_is_scoped_and_complete() {
    assert!(CLIENT.contains("resource broker"));
    for operation in [
        "configured:",
        "list-tools:",
        "search-tools:",
        "select-tool:",
        "feature:",
        "watch:",
    ] {
        assert!(CLIENT.contains(operation), "missing broker operation: {operation}");
    }
    assert!(MCP_WORLDS.contains("world mcp-client-management"));
}

#[test]
fn broker_events_carry_identity_order_and_freshness() {
    for field in [
        "server: server-id",
        "sequence: u64",
        "connection-generation: u64",
        "catalog-generation: u64",
        "auth-generation: u64",
    ] {
        assert!(CLIENT.contains(field), "missing event field: {field}");
    }
    assert!(CLIENT.contains("overflow"));
    assert!(!CLIENT.contains("method: string"));
}

#[test]
fn selected_tool_binds_advertisement_and_call_to_one_definition() {
    for field in [
        "advertised-name: string",
        "definition: mcp-tool",
        "runtime-generation: u64",
        "authority-id: u64",
        "definition-digest: list<u8>",
        "advertise: async func()",
        "validate: async func(arguments-json: string)",
        "call: async func(arguments-json: string, meta: call-meta)",
    ] {
        assert!(CLIENT.contains(field), "missing selected-tool field: {field}");
    }
    assert!(CLIENT.contains("rejected(advertisement-payload)"));
}

#[test]
fn embedded_resources_preserve_nested_annotations_and_metadata() {
    let start = TYPES
        .find("record embedded-resource")
        .expect("embedded-resource record");
    let record = &TYPES[start..TYPES[start..].find('}').expect("record end") + start];
    assert!(record.contains("annotations-json: option<string>"));
    assert!(record.contains("metadata-json: option<string>"));
}

#[test]
fn interactive_results_transfer_a_single_use_continuation() {
    assert!(SERVER.contains("input-required(own<continuation>)"));
    assert!(SERVER.contains("resume: async func(answers: list<answer>)"));
    assert!(SERVER.contains("abandon: async func()"));
    assert!(CLIENT.contains("resource pending-input"));
    assert!(CLIENT.contains("stale"));
    assert!(CLIENT.contains("conflict"));
}

#[test]
fn mcp_broker_stays_unactivated_until_a_native_adapter_exists() {
    assert!(!ACTIVE_WORLDS.contains("import client"));
    assert!(!ACTIVE_WORLDS.contains("import management"));
}
