//! Refuse stale source and mismatched distributed component provenance.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::PathBuf;
use trogonai_harness_types::ContentHash;

/// A scratch checkout whose `rsworkspace` directory is `.0`, so the build tasks
/// one level above it sit inside the scratch directory too.
struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        if let Some(checkout) = self.0.parent() {
            let _ = std::fs::remove_dir_all(checkout);
        }
    }
}

#[test]
fn source_only_changes_invalidate_trap_and_recovery_artifacts() {
    for (named, guest) in [
        (
            "trogonai-tool-trap-fixture.wasm",
            "crates/harness/trogonai-harness-tool-trap-fixture",
        ),
        (
            "trogonai-workspace-read-tool.wasm",
            "crates/harness/trogonai-harness-workspace-read-tool",
        ),
        (
            "trogonai-list-files-tool.wasm",
            "crates/harness/trogonai-harness-workspace-read-tool",
        ),
        (
            "trogonai-reference-provider.wasm",
            "crates/harness/trogonai-harness-reference-provider",
        ),
        (
            "trogonai-reference-hook.wasm",
            "crates/harness/trogonai-harness-reference-hook",
        ),
        (
            "trogonai-reference-mcp-server.wasm",
            "crates/harness/trogonai-harness-reference-mcp-server",
        ),
        ("trogonai-herdr-hook.wasm", "crates/harness/trogonai-harness-herdr-hook"),
        (
            "trogonai-reference-hook-second.wasm",
            "crates/harness/trogonai-harness-reference-hook",
        ),
        (
            "trogonai-reference-hook-invalid.wasm",
            "crates/harness/trogonai-harness-reference-hook",
        ),
        (
            "trogonai-reference-hook-observer-only.wasm",
            "crates/harness/trogonai-harness-reference-hook",
        ),
    ] {
        let root = TempRoot(
            std::env::temp_dir()
                .join(format!(
                    "trogonai-source-provenance-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos(),
                ))
                .join("rsworkspace"),
        );
        std::fs::create_dir_all(root.0.join("wit")).unwrap();
        std::fs::write(root.0.join("wit/world.wit"), b"package test:fixture; world tool {}").unwrap();
        std::fs::create_dir_all(root.0.join(guest).join("src")).unwrap();
        let source = root.0.join(guest).join("src/lib.rs");
        std::fs::write(&source, b"fn guest() { before(); }").unwrap();
        std::fs::write(root.0.join("Cargo.toml"), b"[workspace]\n").unwrap();
        std::fs::write(root.0.join("Cargo.lock"), b"version = 4\n").unwrap();
        let artifact = root.0.join(named);
        let bytes = b"unchanged artifact bytes";
        std::fs::write(&artifact, bytes).unwrap();
        let digest: String = ContentHash::of(bytes)
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let record = serde_json::json!({
            "artifacts": {(named): digest},
            "wit_sha256": support::wit_tree_sha256_at(&root.0),
            "source_roots": {(named): [guest]},
            "source_inputs": {(named): support::source_record(&root.0, &[guest], &["Cargo.toml", "Cargo.lock"])},
        });
        std::fs::write(root.0.join("provenance.json"), serde_json::to_vec(&record).unwrap()).unwrap();
        support::verify_provenance_at(&artifact, named, &root.0);
        std::fs::write(&source, b"fn guest() { after(); }").unwrap();
        assert!(
            std::panic::catch_unwind(|| support::verify_provenance_at(&artifact, named, &root.0)).is_err(),
            "source-only change must invalidate {named} with unchanged artifact and WIT",
        );
        std::fs::write(&source, b"fn guest() { before(); }").unwrap();
        let added = root.0.join(guest).join("src/added.rs");
        std::fs::write(&added, b"fn added() {}").unwrap();
        assert!(
            std::panic::catch_unwind(|| support::verify_provenance_at(&artifact, named, &root.0)).is_err(),
            "a file added to the guest must invalidate {named}",
        );
        std::fs::remove_file(added).unwrap();
        std::fs::write(root.0.join("Cargo.lock"), b"version = 4\n# changed\n").unwrap();
        assert!(
            std::panic::catch_unwind(|| { support::verify_provenance_at(&artifact, named, &root.0) }).is_err(),
            "changed Cargo inputs must invalidate {named}",
        );
        std::fs::write(root.0.join("Cargo.lock"), b"version = 4\n").unwrap();
        let mut missing = record;
        missing.as_object_mut().unwrap().remove("source_inputs");
        std::fs::write(root.0.join("provenance.json"), serde_json::to_vec(&missing).unwrap()).unwrap();
        assert!(
            std::panic::catch_unwind(|| { support::verify_provenance_at(&artifact, named, &root.0) }).is_err(),
            "missing source provenance must refuse {named}",
        );
    }
}

#[cfg(unix)]
#[test]
fn ci_verifies_the_complete_product_manifest_and_current_source() {
    let crate_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let task = crate_root.join("../../../../.config/mise/tasks/github/workflows/ci-cargo/verify-component-provenance");
    let output = std::process::Command::new("python3")
        .arg(crate_root.join("tests/fixtures/component_provenance.py"))
        .arg(task)
        .output()
        .expect("run the CI provenance verifier acceptance");
    assert!(
        output.status.success(),
        "CI provenance verifier acceptance failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn core_embed_and_terminal_refuse_changed_shared_source_inputs() {
    for (named, guest, directories) in [
        (
            "trogonai-core.wasm",
            "crates/harness/trogonai-harness-core-component",
            vec![
                "crates/harness/trogonai-harness-guest-runtime",
                "crates/harness/trogonai-harness-acp",
                "crates/harness/trogonai-harness-composition",
            ],
        ),
        (
            "trogonai-embed.wasm",
            "crates/harness/trogonai-harness-core-component",
            vec![
                "crates/harness/trogonai-harness-guest-runtime",
                "crates/harness/trogonai-harness-acp",
                "crates/harness/trogonai-harness-composition",
            ],
        ),
        (
            "trogonai-term.wasm",
            "crates/harness/trogonai-harness-term",
            vec![
                "crates/harness/trogonai-harness-guest-runtime",
                "crates/harness/trogonai-harness-acp",
                "crates/harness/trogonai-harness-composition",
                "crates/harness/trogonai-harness-core",
                "crates/harness/trogonai-harness-tui",
            ],
        ),
    ] {
        let root = TempRoot(
            std::env::temp_dir()
                .join(format!(
                    "trogonai-render-provenance-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos(),
                ))
                .join("rsworkspace"),
        );
        std::fs::create_dir_all(root.0.join("wit")).unwrap();
        std::fs::write(
            root.0.join("wit/world.wit"),
            b"package fixture:render; world example {}",
        )
        .unwrap();
        let before = b"pub fn source() { before(); }";
        for directory in directories.iter().copied().chain(std::iter::once(guest)) {
            let source = root.0.join(directory).join("src/lib.rs");
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::write(source, before).unwrap();
        }
        let tasks = root.0.join("../.config/mise/tasks/harness");
        std::fs::create_dir_all(&tasks).unwrap();
        for task in [
            "components",
            "components-build",
            "component-provenance",
            "component-core",
            "component-embed",
            "component-term",
        ] {
            std::fs::write(tasks.join(task), b"#!/bin/sh\nexit 0\n").unwrap();
        }
        std::fs::write(root.0.join("Cargo.toml"), b"[workspace]\n").unwrap();
        std::fs::write(root.0.join("Cargo.lock"), b"version = 4\n").unwrap();
        let clock = "wasm-shared/wasi_clock.rs";
        std::fs::create_dir_all(root.0.join("wasm-shared")).unwrap();
        std::fs::write(root.0.join(clock), before).unwrap();
        let artifact = root.0.join(named);
        let artifact_bytes = b"unchanged component bytes";
        std::fs::write(&artifact, artifact_bytes).unwrap();
        let digest: String = ContentHash::of(artifact_bytes)
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let roots: Vec<&str> = directories.iter().copied().chain([guest, "wasm-shared"]).collect();
        // The producer records every component task for every artifact.
        let files = [
            "Cargo.toml",
            "Cargo.lock",
            "../.config/mise/tasks/harness/components",
            "../.config/mise/tasks/harness/components-build",
            "../.config/mise/tasks/harness/component-provenance",
            "../.config/mise/tasks/harness/component-core",
            "../.config/mise/tasks/harness/component-embed",
            "../.config/mise/tasks/harness/component-term",
        ];
        let record = serde_json::json!({
            "artifacts": {(named): digest},
            "wit_sha256": support::wit_tree_sha256_at(&root.0),
            "source_roots": {(named): roots},
            "source_inputs": {(named): support::source_record(&root.0, &roots, &files)},
        });
        let record_path = root.0.join("provenance.json");
        std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        support::verify_provenance_at(&artifact, named, &root.0);
        for changed in directories
            .iter()
            .copied()
            .chain(std::iter::once(guest))
            .map(|directory| format!("{directory}/src/lib.rs"))
            .chain(std::iter::once(clock.to_owned()))
        {
            std::fs::write(root.0.join(&changed), b"pub fn source() { after(); }").unwrap();
            assert!(
                std::panic::catch_unwind(|| support::verify_provenance_at(&artifact, named, &root.0)).is_err(),
                "source-only change in {changed} must refuse stale {named}",
            );
            assert_eq!(std::fs::read(&artifact).unwrap(), artifact_bytes);
            std::fs::write(root.0.join(&changed), before).unwrap();
        }
        for directory in &directories {
            let added = root.0.join(directory).join("src/added.rs");
            std::fs::write(&added, before).unwrap();
            assert!(
                std::panic::catch_unwind(|| support::verify_provenance_at(&artifact, named, &root.0)).is_err(),
                "a file added to {directory} must refuse stale {named}",
            );
            std::fs::remove_file(added).unwrap();
        }
        for task in [
            "component-provenance",
            if named == "trogonai-term.wasm" {
                "component-term"
            } else {
                "component-core"
            },
            if named == "trogonai-embed.wasm" {
                "component-embed"
            } else if named == "trogonai-term.wasm" {
                "component-term"
            } else {
                "component-core"
            },
        ] {
            let path = tasks.join(task);
            std::fs::write(&path, b"#!/bin/sh\nexit 1\n").unwrap();
            assert!(
                std::panic::catch_unwind(|| support::verify_provenance_at(&artifact, named, &root.0)).is_err(),
                "changed build task must refuse {named}"
            );
            std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        }
        let mut missing = record;
        missing.as_object_mut().unwrap().remove("source_inputs");
        std::fs::write(record_path, serde_json::to_vec(&missing).unwrap()).unwrap();
        assert!(
            std::panic::catch_unwind(|| support::verify_provenance_at(&artifact, named, &root.0)).is_err(),
            "missing source provenance must refuse {named}"
        );
    }
}
fn bound_durable_provenance_fixture() -> (TempRoot, PathBuf, serde_json::Value) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let root = TempRoot(
        std::env::temp_dir()
            .join(format!(
                "trogonai-bound-source-provenance-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ))
            .join("rsworkspace"),
    );
    let inputs: &[(&str, &[u8])] = &[
        (
            "Cargo.toml",
            b"[workspace]\nmembers = [\"crates/harness/*\"]\nresolver = \"3\"\n",
        ),
        ("Cargo.lock", b"version = 4\n"),
        (".cargo/config.toml", b"[net]\noffline = true\n"),
        (
            "../.config/mise/tasks/harness/components",
            b"aggregate fixture producer\n",
        ),
        (
            "../.config/mise/tasks/harness/components-build",
            b"aggregate fixture build\n",
        ),
        (
            "../.config/mise/tasks/harness/component-provenance",
            b"fixture provenance producer\n",
        ),
        (
            "../.config/mise/tasks/harness/component-durable-bound-embed",
            b"bound fixture producer\n",
        ),
        // Real manifests: the producer asks Cargo for the guest's path
        // dependencies. Nothing lists tool-text; the producer must find it
        // through acp.
        (
            "crates/harness/trogonai-harness-core-component/Cargo.toml",
            b"[package]\nname = \"trogonai-harness-core-component\"\nversion = \"0.0.1\"\nedition = \"2024\"\n\
              [dependencies]\ntrogonai-harness-acp = { path = \"../trogonai-harness-acp\" }\n\
              [package.metadata.wasm-guest.artifacts]\ntrogonai-durable-bound-embed = {}\n",
        ),
        (
            "crates/harness/trogonai-harness-acp/Cargo.toml",
            b"[package]\nname = \"trogonai-harness-acp\"\nversion = \"0.0.1\"\nedition = \"2024\"\n\
              [lib]\npath = \"src/provider.rs\"\n\
              [dependencies]\ntrogonai-harness-tool-text = { path = \"../trogonai-harness-tool-text\" }\n",
        ),
        (
            "crates/harness/trogonai-harness-tool-text/Cargo.toml",
            b"[package]\nname = \"trogonai-harness-tool-text\"\nversion = \"0.0.1\"\nedition = \"2024\"\n",
        ),
        (
            "crates/harness/trogonai-harness-tool-text/src/lib.rs",
            b"fn text() { before(); }\n",
        ),
        (
            "crates/harness/trogonai-harness-core-component/src/lib.rs",
            b"fn guest() { before(); }\n",
        ),
        (
            "crates/harness/trogonai-harness-acp/src/provider.rs",
            b"fn core() { before(); }\n",
        ),
        ("wasm-shared/context_adapter.rs", b"fn adapter() { before(); }\n"),
        ("wasm-shared/wasi_clock.rs", b"fn clock() { before(); }\n"),
    ];
    for (relative, bytes) in inputs {
        let path = root.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
    }
    let named = "trogonai-durable-bound-embed.wasm";
    let roots = [
        "crates/harness/trogonai-harness-acp",
        "crates/harness/trogonai-harness-core-component",
        "crates/harness/trogonai-harness-tool-text",
        "wasm-shared",
        ".cargo",
    ];
    let files = [
        "Cargo.toml",
        "Cargo.lock",
        "../.config/mise/tasks/harness/components",
        "../.config/mise/tasks/harness/components-build",
        "../.config/mise/tasks/harness/component-provenance",
        "../.config/mise/tasks/harness/component-durable-bound-embed",
    ];
    std::fs::create_dir_all(root.0.join("wit")).unwrap();
    std::fs::write(root.0.join("wit/world.wit"), b"package test:fixture; world bound {}\n").unwrap();
    let artifact = root.0.join(named);
    let bytes = b"unchanged bound artifact bytes";
    std::fs::write(&artifact, bytes).unwrap();
    let record = serde_json::json!({
        "artifacts": {(named): ContentHash::of(bytes).to_string()},
        "wit_sha256": support::wit_tree_sha256_at(&root.0),
        "source_roots": {(named): roots},
        "source_inputs": {(named): support::source_record(&root.0, &roots, &files)},
    });
    std::fs::write(root.0.join("provenance.json"), serde_json::to_vec(&record).unwrap()).unwrap();
    support::verify_provenance_at(&artifact, named, &root.0);
    (root, artifact, record)
}

#[test]
fn bound_durable_source_only_changes_invalidate_unchanged_artifact() {
    let (root, artifact, _) = bound_durable_provenance_fixture();
    for relative in [
        "crates/harness/trogonai-harness-core-component/src/lib.rs",
        "crates/harness/trogonai-harness-acp/src/provider.rs",
        "wasm-shared/context_adapter.rs",
        "wasm-shared/wasi_clock.rs",
        "Cargo.lock",
        ".cargo/config.toml",
        "../.config/mise/tasks/harness/component-durable-bound-embed",
    ] {
        let path = root.0.join(relative);
        let before = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"changed source bytes\n").unwrap();
        assert!(
            std::panic::catch_unwind(|| {
                support::verify_provenance_at(&artifact, "trogonai-durable-bound-embed.wasm", &root.0)
            })
            .is_err(),
            "source-only change must invalidate the bound durable artifact: {relative}"
        );
        std::fs::write(&path, before).unwrap();
        support::verify_provenance_at(&artifact, "trogonai-durable-bound-embed.wasm", &root.0);
    }
}

#[test]
fn bound_durable_artifact_requires_its_source_input_record() {
    let (root, artifact, mut record) = bound_durable_provenance_fixture();
    record["source_inputs"]
        .as_object_mut()
        .unwrap()
        .remove("trogonai-durable-bound-embed.wasm");
    std::fs::write(root.0.join("provenance.json"), serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(
        std::panic::catch_unwind(|| {
            support::verify_provenance_at(&artifact, "trogonai-durable-bound-embed.wasm", &root.0)
        })
        .is_err(),
        "missing bound source provenance must refuse an unchanged artifact"
    );
}

fn produce_output_fixture(root: &std::path::Path) {
    let crate_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = std::process::Command::new("python3")
        .arg(crate_root.join("tests/fixtures/component_source_outputs.py"))
        .arg(crate_root.join("../../../../.config/mise/tasks/harness/component-provenance"))
        .arg(root)
        .arg("trogonai-durable-bound-embed.wasm")
        .output()
        .expect("run the actual source provenance producer");
    assert!(
        output.status.success(),
        "actual source provenance producer failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn ignored_sources_fixture_locks_keep_freshness_guards() {
    let (root, artifact, _) = bound_durable_provenance_fixture();
    produce_output_fixture(&root.0);
    support::verify_provenance_at(&artifact, "trogonai-durable-bound-embed.wasm", &root.0);
    let original_artifact = std::fs::read(&artifact).unwrap();
    let required = [
        "crates/harness/trogonai-harness-core-component/src/lib.rs".to_owned(),
        "crates/harness/trogonai-harness-acp/src/provider.rs".to_owned(),
        "crates/harness/trogonai-harness-tool-text/src/lib.rs".to_owned(),
        "wasm-shared/context_adapter.rs".to_owned(),
        "../.config/mise/tasks/harness/component-durable-bound-embed".to_owned(),
        "../.config/mise/tasks/harness/component-provenance".to_owned(),
        "Cargo.lock".to_owned(),
        ".cargo/config.toml".to_owned(),
        "wit/world.wit".to_owned(),
    ];
    for relative in required {
        let path = root.0.join(&relative);
        let original = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"changed required input\n").unwrap();
        assert!(
            std::panic::catch_unwind(|| support::verify_provenance_at(
                &artifact,
                "trogonai-durable-bound-embed.wasm",
                &root.0
            ))
            .is_err(),
            "a required input must still invalidate unchanged component bytes: {relative}",
        );
        assert_eq!(std::fs::read(&artifact).unwrap(), original_artifact);
        std::fs::write(path, original).unwrap();
        support::verify_provenance_at(&artifact, "trogonai-durable-bound-embed.wasm", &root.0);
    }
}
