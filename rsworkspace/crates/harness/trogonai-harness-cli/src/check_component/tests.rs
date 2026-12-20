use serde_json::json;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::ToolName;

use super::*;

#[test]
fn no_declared_check_registers_nothing() {
    let mut registry = Registry::new();
    register(
        &mut registry,
        Some(&Checks::default()),
        Path::new("/nonexistent"),
        None,
        &MapEnvironment::new(),
        Arc::new(FixedClock::new()),
        Arc::new(Tracer::disabled()),
    )
    .expect("nothing to serve");
    assert!(registry.get(&ToolName::new("run_check").unwrap()).is_none());
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs the check tool component; run mise run harness:components"
)]
fn a_declared_check_is_served_with_its_name_and_purpose_in_the_schema() {
    // The directory the build script checked.
    let directory = option_env!("TROGONAI_HARNESS_COMPONENTS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components"),
        PathBuf::from,
    );
    let workspace = tempfile::tempdir().expect("workspace");
    let profile = tempfile::tempdir().expect("profile");
    let checks = Checks::parse(&json!({
        "format": {
            "description": "Checks sample.rs formatting.",
            "program": "/bin/true",
            "inputs": ["sample.rs"]
        }
    }))
    .expect("valid");
    let environment = MapEnvironment::new().with(VARIABLE, directory.to_string_lossy().as_ref());
    let mut registry = Registry::new();
    register(
        &mut registry,
        Some(&checks),
        workspace.path(),
        Some(profile.path()),
        &environment,
        Arc::new(FixedClock::new()),
        Arc::new(Tracer::disabled()),
    )
    .expect("served");
    let tool = registry
        .get(&ToolName::new("run_check").unwrap())
        .expect("run_check is registered");
    let spec = tool.spec();
    assert!(
        spec.description.contains("`format`: Checks sample.rs formatting."),
        "{}",
        spec.description
    );
    assert_eq!(spec.input_schema["properties"]["name"]["enum"], json!(["format"]));
    assert_eq!(spec.input_schema["required"], json!(["name"]));
}

#[test]
fn receipts_for_two_workspaces_are_kept_apart() {
    let one = tempfile::tempdir().expect("one");
    let two = tempfile::tempdir().expect("two");
    let profile = Path::new("/profile");
    let first = receipts_directory(Some(profile), one.path()).expect("absolute profile");
    let second = receipts_directory(Some(profile), two.path()).expect("absolute profile");
    assert_ne!(first, second);
    assert!(first.starts_with("/profile/cache/check-receipts"));
    assert_eq!(receipts_directory(Some(Path::new("relative")), one.path()), None);
    assert_eq!(receipts_directory(None, one.path()), None);
}
