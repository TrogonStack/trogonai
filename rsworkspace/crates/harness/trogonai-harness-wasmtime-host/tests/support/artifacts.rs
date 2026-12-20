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
    record_beside(path).is_some_and(|record| record["builder"].as_str() == Some("bazel"))
}

/// The provenance record beside `path`, if there is a readable one.
fn record_beside(path: &Path) -> Option<serde_json::Value> {
    let record = std::fs::read_to_string(path.parent()?.join(PROVENANCE_FILE)).ok()?;
    serde_json::from_str(&record).ok()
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
    if !bazel_built {
        let inputs = current_source_inputs(root, &record, named).unwrap_or_else(|| {
            panic!(
                "{named} has no source roots and inputs in {}; run `mise run harness:components`",
                record_path.display()
            )
        });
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
        // A restored component names the commit it was built from separately.
        record["built_from_commit"]
            .as_str()
            .or(record["commit"].as_str())
            .unwrap_or("?"),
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
    for (relative, digest) in files {
        lines.push_str(&digest);
        lines.push_str("  ");
        lines.push_str(&relative);
        lines.push('\n');
    }
    hex(&ContentHash::of(lines.as_bytes()))
}

/// The source inputs `component-provenance` recorded for `named`, hashed again
/// from `root`: every file now under each recorded source root (the guest's
/// path-dependency closure and the shared directories, but not a root's own
/// `target/`) and every other recorded file that still exists. A file added
/// under a root, or one changed or removed anywhere, makes this differ from
/// the record. `None` when the record names no roots or inputs for `named`.
pub(crate) fn current_source_inputs(
    root: &Path,
    record: &serde_json::Value,
    named: &str,
) -> Option<BTreeMap<String, String>> {
    let roots = record["source_roots"][named]
        .as_array()?
        .iter()
        .map(serde_json::Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    let recorded = record["source_inputs"][named].as_object()?;
    Some(hashed_inputs(root, &roots, recorded.keys().map(String::as_str)))
}

/// The digest of every file now under `roots` (but not a root's own
/// `target/`) and of each of `files` that exists, by path relative to `root`.
fn hashed_inputs<'a>(root: &Path, roots: &[&str], files: impl Iterator<Item = &'a str>) -> BTreeMap<String, String> {
    let mut inputs = BTreeMap::new();
    for source_root in roots {
        let directory = root.join(source_root);
        if directory.is_dir() {
            collect_files(&directory, root, Some(&directory.join("target")), &mut inputs);
        }
    }
    for relative in files {
        if !inputs.contains_key(relative)
            && let Ok(bytes) = std::fs::read(root.join(relative))
        {
            inputs.insert(relative.to_owned(), hex(&ContentHash::of(&bytes)));
        }
    }
    inputs
}

/// The `source_inputs` `component-provenance` would record now for a guest
/// built from the source `roots` and the single `files`, for tests that write
/// their own provenance records.
pub(crate) fn source_record(root: &Path, roots: &[&str], files: &[&str]) -> BTreeMap<String, String> {
    hashed_inputs(root, roots, files.iter().copied())
}

/// The source inputs the provenance record beside `path` holds for `named`.
pub(crate) fn recorded_source_inputs(path: &Path, named: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    record_beside(path)?["source_inputs"][named].as_object().cloned()
}

fn collect_files(dir: &Path, root: &Path, skip: Option<&Path>, into: &mut BTreeMap<String, String>) {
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
            let bytes = std::fs::read(&path).expect("a source file is readable");
            into.insert(relative, hex(&ContentHash::of(&bytes)));
        }
    }
}

fn hex(hash: &ContentHash) -> String {
    hash.as_bytes().iter().map(|byte| format!("{byte:02x}")).collect()
}
