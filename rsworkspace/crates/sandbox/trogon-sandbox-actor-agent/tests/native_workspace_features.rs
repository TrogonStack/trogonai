//! Check the feature boundary without invoking Cargo inside the test sandbox.
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Manifest {
    features: BTreeMap<String, BTreeSet<String>>,
}

fn features() -> Result<BTreeMap<String, BTreeSet<String>>, toml::de::Error> {
    let package: Manifest = toml::from_str(include_str!("../Cargo.toml"))?;
    Ok(package.features)
}

#[test]
fn default_builds_keep_native_workspace_capability() -> Result<(), toml::de::Error> {
    let features = features()?;
    assert!(features["default"].contains("server"));
    assert!(features["default"].contains("native-workspace"));
    let native = &features["native-workspace"];
    assert!(native.contains("server"));
    assert!(native.contains("trogon-sandbox-workspace-index/native"));
    Ok(())
}

#[test]
fn server_only_builds_omit_native_workspace_git2() -> Result<(), toml::de::Error> {
    let features = features()?;
    let server = &features["server"];
    assert!(!server.contains("native-workspace"));
    assert!(!server.contains("trogon-sandbox-workspace-index/native"));
    Ok(())
}
