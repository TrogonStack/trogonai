//! Scoped artifact and image service contract regression tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

const ARTIFACTS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/artifacts.wit"));
const WORLDS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/worlds.wit"));
const STORAGE: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/storage.rs"));

#[test]
fn artifact_references_are_metadata_and_handles_are_scoped_authority() {
    for field in [
        "id: artifact-id",
        "scope-id: artifact-scope-id",
        "media-type: string",
        "byte-length: u64",
        "sha256: list<u8>",
        "expires-at-millis: option<u64>",
    ] {
        assert!(ARTIFACTS.contains(field), "missing artifact field: {field}");
    }
    assert!(ARTIFACTS.contains("resource scope"));
    assert!(ARTIFACTS.contains("resource artifact"));
    assert!(ARTIFACTS.contains("current-scope: async func()"));
}

#[test]
fn authority_bearing_artifact_and_workspace_values_are_not_plain_strings() {
    for value_object in [
        "record artifact-id",
        "record artifact-scope-id",
        "record workspace-id",
        "record relative-path",
        "record workspace-file-source",
    ] {
        assert!(
            ARTIFACTS.contains(value_object),
            "missing artifact value object: {value_object}"
        );
    }
    assert!(ARTIFACTS.contains("workspace: workspace-id"));
    assert!(ARTIFACTS.contains("path: relative-path"));
    assert!(ARTIFACTS.contains("workspace-file(workspace-file-source)"));
    assert!(!ARTIFACTS.contains("workspace-file(string)"));
}

#[test]
fn artifact_format_and_range_semantics_are_explicit() {
    assert!(ARTIFACTS.contains("trogonai-rich-content-v1"));
    assert!(ARTIFACTS.contains("rich-content(list<content>)"));
    assert!(ARTIFACTS.contains("binary(binary-content)"));
    for field in ["offset: u64", "next-offset: u64", "total-bytes: u64", "end: bool"] {
        assert!(ARTIFACTS.contains(field), "missing read field: {field}");
    }
    assert!(ARTIFACTS.contains("search-text: async func("));
}

#[test]
fn artifact_content_preserves_non_text_boundaries() {
    for shape in [
        "json(string)",
        "image(binary-content)",
        "audio(binary-content)",
        "resource-link(resource-link)",
        "embedded(embedded-resource)",
    ] {
        assert!(ARTIFACTS.contains(shape), "missing content shape: {shape}");
    }
}

#[test]
fn image_service_returns_verified_artifact_metadata() {
    assert!(ARTIFACTS.contains("interface images"));
    for field in [
        "artifact: artifact-ref",
        "media-type: string",
        "width: u32",
        "height: u32",
        "byte-length: u64",
        "sha256: list<u8>",
    ] {
        assert!(ARTIFACTS.contains(field), "missing image field: {field}");
    }
    assert!(ARTIFACTS.contains("owner: borrow<scope>"));
}

#[test]
fn terminal_activates_artifact_services_without_broadening_core() {
    let core = WORLDS
        .split("world core")
        .nth(1)
        .expect("core world")
        .split("world terminal")
        .next()
        .expect("core body");
    let terminal = WORLDS
        .split("world terminal")
        .nth(1)
        .expect("terminal world")
        .split("world artifact-services")
        .next()
        .expect("terminal body");
    assert!(!core.contains("import artifacts"));
    assert!(!core.contains("import images"));
    assert!(terminal.contains("import artifacts"));
    assert!(terminal.contains("import images"));
}

#[test]
fn backend_reuse_stays_inside_host_store_slots() {
    for slot in [
        "with_sessions",
        "with_oauth",
        "with_config",
        "with_history",
        "with_results",
    ] {
        assert!(STORAGE.contains(slot), "missing HostStores slot: {slot}");
    }
    assert!(!WORLDS.contains("storage-provider"));
    assert!(!WORLDS.contains("nats"));
}
