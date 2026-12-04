//! Finding the built component artifacts the running-component tests need,
//! and refusing the ones that are not what they claim to be.
//!
//! A test that quietly returns `Ok` because `trogonai-harness-core.wasm` was never built
//! reports a pass for something nobody ran, which is the one outcome this
//! suite must not produce. So a missing artifact is a failure that names the
//! command that builds it. The only way past it is [`SKIP_ENV`], set
//! deliberately, and even then the test prints why it did nothing. When set,
//! it skips even if artifacts are present.
//!
//! An artifact that is there is only evidence if it is the artifact
//! `mise run harness:components` built from the `wit/` this test binary's bindings
//! came from. The task records that in `provenance.json` beside the
//! artifacts (`mise run harness:component-provenance`); [`required_component`]
//! checks the artifact's bytes and the `wit/` tree against it and fails,
//! naming the task, when either has moved on. [`ALLOW_STALE_ENV`] turns the
//! `wit/` mismatch into a printed warning for local iteration; the bytes
//! must always match.
//!
//!
//! The tool-role crate compiles this file too, for the unit tests that moved
//! there with the code they cover, so it names no host-crate item.
#![allow(dead_code)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "test support reads the variables the test runner and the developer set to locate artifacts and to opt out; there is no injected environment in a test binary"
    )
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use trogonai_harness_types::ContentHash;

/// Set to `1` to skip the tests that need a built artifact, with a printed note.
pub const SKIP_ENV: &str = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS";

/// Set to `1` to run against an artifact built from a different `wit/` tree,
/// with a printed warning, instead of failing.
pub const ALLOW_STALE_ENV: &str = "TROGONAI_AGENT_ALLOW_STALE_COMPONENTS";

/// What `mise run harness:components` writes beside the artifacts it built.
const PROVENANCE_FILE: &str = "provenance.json";

/// The `trogonai` workspace root this test binary was built from.
fn workspace() -> &'static Path {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        // Bazel hands a package-relative manifest directory; resolve it in the
        // runfiles tree so child processes with another cwd find the artifacts.
        let manifest = match (
            manifest.is_relative(),
            std::env::var_os("TEST_SRCDIR"),
            std::env::var_os("TEST_WORKSPACE"),
        ) {
            (true, Some(srcdir), Some(name)) => PathBuf::from(srcdir).join(name).join(manifest),
            _ => manifest.to_path_buf(),
        };
        manifest
            .ancestors()
            .nth(3)
            .expect("the host crate lives three levels below the workspace")
            .to_path_buf()
    })
}

/// The built artifact named `named`, or `None` if it was never built.
pub fn component_artifact(named: &str) -> Option<PathBuf> {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace().join("target"));
    let path = target.join("components").join(named);
    path.is_file().then_some(path)
}

/// The built artifact named `named`, or `None` when [`SKIP_ENV`] is set,
/// failing the test when it is not there or is not the artifact its
/// provenance describes.
///
/// # Panics
///
/// Unless [`SKIP_ENV`] is set: panics when the artifact is missing, when it
/// has no provenance record or does not match the one it has, or when the
/// `wit/` tree has changed since it was built and [`ALLOW_STALE_ENV`] is not
/// set. Every message names the task that puts things right.
#[must_use]
pub fn required_component(named: &str) -> Option<PathBuf> {
    let path = built_unless_skipping(named, named)?;
    verify_provenance(&path, named);
    Some(path)
}

/// Every artifact `mise run harness:components` recorded in its provenance, by name,
/// or `None` when [`SKIP_ENV`] is set.
///
/// # Panics
///
/// Unless [`SKIP_ENV`] is set: panics when there is no provenance record, or
/// when the record lists no artifacts.
#[must_use]
pub fn recorded_components() -> Option<Vec<String>> {
    let record_path = built_unless_skipping(PROVENANCE_FILE, "the component provenance record")?;
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&record_path).expect("provenance.json is readable"))
            .expect("provenance.json is the JSON the task writes");
    let names: Vec<String> = record["artifacts"]
        .as_object()
        .map(|artifacts| artifacts.keys().cloned().collect())
        .unwrap_or_default();
    assert!(
        !names.is_empty(),
        "{} records no artifacts; run `mise run harness:components`",
        record_path.display()
    );
    Some(names)
}

/// Load a test-only component with its separate provenance record.
pub fn required_test_component(named: &str) -> PathBuf {
    let path = component_artifact(&format!("test-fixtures/{named}"))
        .expect("test fixture missing; run `mise run harness:component-test-fixtures`");
    verify_provenance(&path, named);
    path
}

/// `named` from the components directory, `None` with a printed note when
/// [`SKIP_ENV`] is set, or a failure naming the task that builds `what`.
fn built_unless_skipping(named: &str, what: &str) -> Option<PathBuf> {
    if skipping() {
        eprintln!("SKIPPED: {what} is needed and {SKIP_ENV} is set");
        return None;
    }
    Some(component_artifact(named).unwrap_or_else(|| {
        panic!(
            "{what} is not built. Run `mise run harness:components` first, or set \
             {SKIP_ENV}=1 to skip the tests that need it."
        )
    }))
}

/// Whether the caller asked for the tests that need artifacts to skip.
fn skipping() -> bool {
    std::env::var(SKIP_ENV).is_ok_and(|value| value == "1")
}

/// Whether the caller accepts an artifact built from an older `wit/` tree.
fn allowing_stale() -> bool {
    std::env::var(ALLOW_STALE_ENV).is_ok_and(|value| value == "1")
}

/// Holds `named` at `path` to the record `mise run harness:components` left beside it.
/// Whether the provenance record beside `path` says Bazel built it, in which
/// case the checkout's sources are not part of the test's inputs.
pub(crate) fn built_by_bazel(path: &Path) -> bool {
    let record = path.parent().map(|directory| directory.join(PROVENANCE_FILE));
    record
        .and_then(|record| std::fs::read_to_string(record).ok())
        .and_then(|record| serde_json::from_str::<serde_json::Value>(&record).ok())
        .is_some_and(|record| record["builder"].as_str() == Some("bazel"))
}

fn verify_provenance(path: &Path, named: &str) {
    verify_provenance_at(path, named, workspace());
}

pub(crate) fn verify_provenance_at(path: &Path, named: &str, root: &Path) {
    let record_path = path
        .parent()
        .expect("an artifact has a directory")
        .join(PROVENANCE_FILE);
    let record = std::fs::read_to_string(&record_path).unwrap_or_else(|_| {
        panic!(
            "{named} has no provenance record at {}. An artifact nobody can \
             say where it came from is not evidence; run `mise run harness:components`.",
            record_path.display()
        )
    });
    let record: serde_json::Value = serde_json::from_str(&record).expect("provenance.json is the JSON the task writes");
    let recorded = record["artifacts"][named].as_str().unwrap_or_else(|| {
        panic!(
            "{named} is not in {}; run `mise run harness:components`",
            record_path.display()
        )
    });
    let actual = hex(&ContentHash::of(
        &std::fs::read(path).expect("the artifact is readable"),
    ));
    assert_eq!(
        actual,
        recorded,
        "{named} is not the artifact `mise run harness:components` recorded in {}. \
         Something replaced it since; run `mise run harness:components`.",
        record_path.display()
    );

    let built_from = record["wit_sha256"].as_str().unwrap_or("");
    let wit_now = wit_tree_sha256_at(root);
    if built_from != wit_now {
        let message = format!(
            "{named} was built from a different wit/ tree than this test binary's \
             bindings (recorded {built_from}, now {wit_now}). A pass against it \
             proves nothing about the current contract; run `mise run harness:components`, \
             or set {ALLOW_STALE_ENV}=1 to run anyway with this warning."
        );
        assert!(allowing_stale(), "{message}");
        eprintln!("STALE: {message}");
    }

    // Bazel builds a component only from the inputs its action declares, so no
    // checkout can hold a guest the build did not see; its record carries the
    // artifact digests and the `wit/` digest, which are checked above.
    let bazel_built = record["builder"].as_str() == Some("bazel");
    let source_inputs = if bazel_built {
        None
    } else {
        component_source_inputs(root, named)
    };
    if let Some(inputs) = source_inputs {
        let current = serde_json::to_value(inputs).expect("source digests are JSON");
        let recorded = &record["source_inputs"][named];
        if recorded != &current {
            let mut changed = std::collections::BTreeSet::new();
            for object in [recorded.as_object(), current.as_object()].into_iter().flatten() {
                for key in object.keys() {
                    if recorded[key] != current[key] {
                        changed.insert(key.as_str());
                    }
                }
            }
            panic!(
                "{named} was built from different guest or build inputs: {changed:?}; run `mise run harness:components`"
            );
        }
    }

    eprintln!(
        "EVIDENCE: {named} built {} from {}{} with {} and {}",
        record["built_at"].as_str().unwrap_or("?"),
        record["commit"].as_str().unwrap_or("?"),
        if record["dirty"].as_bool() == Some(true) {
            " (dirty tree)"
        } else {
            ""
        },
        record["rustc"].as_str().unwrap_or("?"),
        record["wasm_tools"].as_str().unwrap_or("?"),
    );
}

/// The digest `mise run harness:component-provenance` records for `wit/`: every
/// file under it, in byte order of its path, as the `<sha256>  <path>` lines
/// `shasum` prints, digested once more. Keep the two in step.
pub(crate) fn wit_tree_sha256_at(root: &Path) -> String {
    let mut files = BTreeMap::new();
    collect_files(&root.join("wit"), root, None, &mut files);
    let mut lines = String::new();
    for (relative, bytes) in files {
        lines.push_str(&hex(&ContentHash::of(&bytes)));
        lines.push_str("  ");
        lines.push_str(&relative);
        lines.push('\n');
    }
    hex(&ContentHash::of(lines.as_bytes()))
}

/// The guest crate and build task an artifact is built from, as
/// `.config/mise/tasks/harness/component-provenance` records them: the guest
/// directory relative to the workspace and the task path relative to it.
fn component_guest(named: &str) -> Option<(&'static str, &'static str)> {
    let (guest, task) = match named {
        "trogonai-core.wasm" => ("crates/harness/trogonai-harness-core-component", "component-core"),
        "trogonai-embed.wasm" => ("crates/harness/trogonai-harness-core-component", "component-embed"),
        "trogonai-term.wasm" => ("crates/harness/trogonai-harness-term", "component-term"),
        "trogonai-durable-embed.wasm" => (
            "crates/harness/trogonai-harness-core-component",
            "component-durable-embed",
        ),
        "trogonai-durable-bound-embed.wasm" => (
            "crates/harness/trogonai-harness-core-component",
            "component-durable-bound-embed",
        ),
        "trogonai-reference-hook-second.wasm"
        | "trogonai-reference-hook-invalid.wasm"
        | "trogonai-reference-hook-observer-only.wasm"
        | "trogonai-reference-hook-status.wasm" => (
            "crates/harness/trogonai-harness-reference-hook",
            "component-test-fixtures",
        ),
        "trogonai-reference-provider.wasm" => (
            "crates/harness/trogonai-harness-reference-provider",
            "component-reference-roles",
        ),
        "trogonai-reference-hook.wasm" => (
            "crates/harness/trogonai-harness-reference-hook",
            "component-reference-roles",
        ),
        "trogonai-reference-mcp-server.wasm" => (
            "crates/harness/trogonai-harness-reference-mcp-server",
            "component-reference-roles",
        ),
        "trogonai-tool-trap-fixture.wasm" => (
            "crates/harness/trogonai-harness-tool-trap-fixture",
            "component-test-fixtures",
        ),
        "trogonai-workspace-read-tool.wasm" | "trogonai-list-files-tool.wasm" => (
            "crates/harness/trogonai-harness-workspace-read-tool",
            "component-workspace-read-tool",
        ),
        "trogonai-grep-tool.wasm" | "trogonai-glob-tool.wasm" => {
            ("crates/harness/trogonai-harness-search-tool", "component-search-tool")
        }
        "trogonai-write-tool.wasm"
        | "trogonai-edit-tool.wasm"
        | "trogonai-create-folder-tool.wasm"
        | "trogonai-delete-tool.wasm"
        | "trogonai-rename-tool.wasm"
        | "trogonai-copy-tool.wasm" => (
            "crates/harness/trogonai-harness-mutation-tool",
            "component-mutation-tool",
        ),
        "trogonai-herdr-hook.wasm" => ("crates/harness/trogonai-harness-herdr-hook", "component-herdr-hook"),
        "trogonai-http-tool.wasm" => ("crates/harness/trogonai-harness-http-tool", "component-http-tool"),
        "trogonai-otlp-exporter.wasm" => (
            "crates/harness/trogonai-harness-otlp-exporter",
            "component-otlp-exporter",
        ),
        "trogonai-desktop-tool.wasm" => ("crates/harness/trogonai-harness-desktop-tool", "component-desktop-tool"),
        "trogonai-check-tool.wasm" => ("crates/harness/trogonai-harness-check-tool", "component-check-tool"),
        "trogonai-process-tool.wasm" => ("crates/harness/trogonai-harness-process-tool", "component-process-tool"),
        "trogonai-pty-tool.wasm" => ("crates/harness/trogonai-harness-pty-tool", "component-pty-tool"),
        "trogonai-lsp.wasm" => ("crates/harness/trogonai-harness-lsp-component", "component-lsp"),
        "trogonai-contract-checker.wasm" => (
            "crates/harness/trogonai-harness-contract-checker",
            "component-contract-checker",
        ),
        "trogonai-contract-approver.wasm" => (
            "crates/harness/trogonai-harness-reference-contract-approver",
            "component-contract-approver",
        ),
        "trogonai-wasi-p3-proof.wasm" => ("crates/harness/trogonai-harness-wasi-p3-proof", "component-proof"),
        "trogonai-script-sandbox.wasm" => ("standalone/trogonai-harness-script-sandbox", "component-script-sandbox"),
        _ => return None,
    };
    Some((guest, task))
}

/// The digests `component-provenance` records as `source_inputs` for `named`:
/// every file of its guest crate, the workspace manifests, the build tasks and
/// the `.cargo` directory, keyed by path relative to the workspace.
pub(crate) fn component_source_inputs(root: &Path, named: &str) -> Option<BTreeMap<String, String>> {
    let (guest, task) = component_guest(named)?;
    let task = format!("../.config/mise/tasks/harness/{task}");
    let mut inputs = BTreeMap::new();
    // A standalone guest keeps its build output in its own target/, which is
    // not a source input.
    collect_files(
        &root.join(guest),
        root,
        Some(&root.join(guest).join("target")),
        &mut inputs,
    );
    for directory in shared_source_directories(named) {
        collect_files(&root.join(directory), root, None, &mut inputs);
    }
    if named == "trogonai-embed.wasm" {
        let core_task = "../.config/mise/tasks/harness/component-core";
        inputs.insert(
            core_task.to_owned(),
            std::fs::read(root.join(core_task)).expect("build task is readable"),
        );
    }
    if matches!(
        named,
        "trogonai-durable-embed.wasm" | "trogonai-durable-bound-embed.wasm"
    ) {
        inputs.insert(
            "wasm-shared/context_adapter.rs".to_owned(),
            std::fs::read(root.join("wasm-shared/context_adapter.rs")).expect("adapter source"),
        );
    }
    if matches!(
        named,
        "trogonai-core.wasm"
            | "trogonai-embed.wasm"
            | "trogonai-durable-embed.wasm"
            | "trogonai-durable-bound-embed.wasm"
            | "trogonai-term.wasm"
    ) {
        inputs.insert(
            "wasm-shared/wasi_clock.rs".to_owned(),
            std::fs::read(root.join("wasm-shared/wasi_clock.rs")).expect("clock source"),
        );
    }
    for relative in [
        "Cargo.toml",
        "Cargo.lock",
        "../.config/mise/tasks/harness/components",
        "../.config/mise/tasks/harness/components-build",
        "../.config/mise/tasks/harness/component-provenance",
        &task,
    ] {
        let path = root.join(relative);
        if path.is_file() {
            inputs.insert(
                relative.to_owned(),
                std::fs::read(path).expect("build input is readable"),
            );
        }
    }
    if root.join(".cargo").is_dir() {
        collect_files(&root.join(".cargo"), root, None, &mut inputs);
    }
    Some(
        inputs
            .into_iter()
            .map(|(path, bytes)| (path, hex(&ContentHash::of(&bytes))))
            .collect(),
    )
}

/// The directories outside its own crate whose sources an artifact is built
/// from. The core component is a thin export of the guest runtime, so the
/// runtime counts for it too.
pub(crate) fn shared_source_directories(named: &str) -> &'static [&'static str] {
    match named {
        "trogonai-core.wasm"
        | "trogonai-embed.wasm"
        | "trogonai-durable-embed.wasm"
        | "trogonai-durable-bound-embed.wasm" => &[
            "crates/harness/trogonai-harness-guest-runtime",
            "crates/harness/trogonai-harness-acp",
            "crates/harness/trogonai-harness-composition",
        ],
        "trogonai-term.wasm" => &[
            "crates/harness/trogonai-harness-guest-runtime",
            "crates/harness/trogonai-harness-acp",
            "crates/harness/trogonai-harness-composition",
            "crates/harness/trogonai-harness-core",
            "crates/harness/trogonai-harness-tui",
        ],
        // The http, desktop and process tools also compile
        // `trogonai-harness-tool-text`, which `component-provenance` does not
        // record for them.
        _ => &[],
    }
}

fn collect_files(dir: &Path, root: &Path, skip: Option<&Path>, into: &mut BTreeMap<String, Vec<u8>>) {
    for entry in std::fs::read_dir(dir).expect("source directory is readable") {
        let path = entry.expect("a directory entry").path();
        if Some(path.as_path()) == skip {
            continue;
        }
        if path.is_dir() {
            collect_files(&path, root, skip, into);
        } else if path.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("under the workspace")
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            into.insert(relative, std::fs::read(&path).expect("a source file is readable"));
        }
    }
}

fn hex(hash: &ContentHash) -> String {
    hash.as_bytes().iter().map(|byte| format!("{byte:02x}")).collect()
}
