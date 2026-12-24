//! Fuzz dependency profiles keep protocol coverage out of Markdown compilation.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn metadata(default_features: bool) -> Value {
    let mut command = Command::new(env!("CARGO"));
    command.args(["metadata", "--format-version", "1", "--locked"]);
    command.arg("--manifest-path");
    command.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"));
    if !default_features {
        command.arg("--no-default-features");
    }
    let output = command.output().expect("Cargo metadata must start");
    assert!(
        output.status.success(),
        "Cargo metadata must succeed before checking the dependency profile: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("Cargo metadata must return JSON")
}

fn dependency_names(metadata: &Value) -> BTreeSet<&str> {
    let resolve = &metadata["resolve"];
    let nodes: BTreeMap<_, _> = resolve["nodes"]
        .as_array()
        .expect("resolved package nodes")
        .iter()
        .map(|node| (node["id"].as_str().expect("package ID"), node))
        .collect();
    let mut pending = vec![resolve["root"].as_str().expect("fuzz root package")];
    let mut reached = BTreeSet::new();
    while let Some(package) = pending.pop() {
        if reached.insert(package) {
            pending.extend(
                nodes[package]["deps"]
                    .as_array()
                    .expect("resolved dependencies")
                    .iter()
                    .map(|dependency| dependency["pkg"].as_str().expect("dependency package ID")),
            );
        }
    }
    metadata["packages"]
        .as_array()
        .expect("package descriptions")
        .iter()
        .filter(|package| reached.contains(package["id"].as_str().expect("package ID")))
        .map(|package| package["name"].as_str().expect("package name"))
        .collect()
}

#[test]
fn markdown_dependencies_do_not_require_a_native_component_engine() {
    let graph = metadata(false);
    let names = dependency_names(&graph);
    assert!(names.contains("trogonai-harness-text"));
    let engines: Vec<_> = names
        .iter()
        .copied()
        .filter(|name| {
            name.starts_with("wasmtime")
                || name.starts_with("cranelift")
                || name.starts_with("pulley")
                || *name == "winch-codegen"
        })
        .collect();
    assert!(
        engines.is_empty(),
        "Markdown fuzzing must not compile native component engines: {engines:?}"
    );
    assert!(!names.contains("trogonai-harness-acp"));
    assert!(!names.contains("trogonai-harness-tools"));
}

#[test]
fn the_default_profile_retains_every_protocol_target() {
    let graph = metadata(true);
    let names = dependency_names(&graph);
    for required in [
        "trogonai-harness-text",
        "trogonai-harness-acp",
        "trogonai-harness-tools",
        "wasmtime",
    ] {
        assert!(names.contains(required), "the default profile retains {required}");
    }
    let root_id = graph["resolve"]["root"].as_str().unwrap();
    let root = graph["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["id"] == root_id)
        .expect("fuzz package");
    let targets: BTreeSet<_> = root["targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|target| target["kind"].as_array().unwrap().iter().any(|kind| kind == "bin"))
        .map(|target| target["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        targets,
        BTreeSet::from([
            "acp_frames",
            "chat_completions_stream",
            "command_classification",
            "command_lex",
            "gateway_stream",
            "lsp_frame",
            "markdown_inline",
            "markdown_stream",
            "mcp_wire",
            "terminal_grid",
            "url_policy",
        ])
    );
}
