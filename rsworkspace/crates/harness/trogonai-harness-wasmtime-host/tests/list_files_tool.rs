//! Guest-driven coverage for the `list_files` tool component, a
//! `workspace-read-tool` role built from the read tool's crate.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::sync::Arc;
use support::required_component;

use futures_executor::block_on;
use std::os::unix::fs::PermissionsExt;
use trogonai_harness_contracts::permission::{ApprovedReadTarget, HeldReadResource, ResolvedReadTarget};
use trogonai_harness_host::{Child, Directory, DirectoryTree, FinalSymlinkPolicy, OpenedRegularFile};
use trogonai_harness_host_native::NativeDirectoryTree;
use trogonai_harness_wasmtime_host::engine;
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::{
    ActivityKind, CallError, Outcome, PermissionTarget, Risk,
};
use trogonai_harness_wasmtime_host::tool_role::{
    ToolRoleCall, ToolRoleRun, ToolRoleState, describe_and_call, load_tool_component,
};
use trogonai_harness_wasmtime_host::workspace_files::WorkspaceFileLimits;
use wasmtime::Engine;
use wasmtime::component::Component;

const SCAN_NOTICE: &str = "Directory scan limited; additional entries may be omitted.\n";
const MORE_NOTICE: &str = "... and more entries (showing first 100)\n";

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-list-files-tool-{label}-{stamp}"));
        fs::create_dir(&path).expect("temporary root");
        Self(path)
    }

    fn path(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.0.join(relative)
    }

    fn state(&self) -> ToolRoleState {
        let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
        state.files.admit("main", &self.0).expect("workspace admitted");
        state
    }

    fn files(&self, directory: &str, count: usize) {
        fs::create_dir_all(self.path(directory)).expect("directory");
        for index in 0..count {
            fs::write(self.path(directory).join(format!("f{index:03}.txt")), b"x").expect("file");
        }
    }
}

impl TempRoot {
    /// The workspace, and the one approved directory outside it lent as well.
    fn lending(&self, target: &ApprovedReadTarget) -> ToolRoleState {
        let mut state = self.state();
        state
            .files
            .admit_target("external-0", target)
            .expect("approved target admitted");
        state
    }

    fn name(&self) -> &str {
        self.0
            .file_name()
            .and_then(|name| name.to_str())
            .expect("a named temporary directory")
    }
}

/// The target as the core hands it over once policy approved it: the object
/// at the canonical path, opened without following a link, with its path and
/// identity read from that same open resource.
fn approved(path: &Path) -> ApprovedReadTarget {
    let canonical = fs::canonicalize(path).expect("canonical path");
    let tree = NativeDirectoryTree::new();
    let root = block_on(tree.root()).expect("root");
    let (identity, held) = if fs::symlink_metadata(&canonical).expect("metadata").is_dir() {
        let mut directory = root;
        for component in canonical.components().skip(1) {
            let name = component.as_os_str().to_str().expect("utf-8 path");
            directory = match block_on(directory.open_child(name)).expect("open child") {
                Child::Directory(directory) => directory,
                Child::SymLink => panic!("canonical path passes through a link"),
            };
        }
        let directory: Arc<dyn Directory> = Arc::from(directory);
        let identity = block_on(directory.identity()).expect("identity");
        (identity, HeldReadResource::Directory(directory))
    } else {
        let file: Arc<dyn OpenedRegularFile> = Arc::from(
            block_on(root.open_read_only_regular(&canonical, FinalSymlinkPolicy::NoFollow)).expect("open file"),
        );
        let identity = block_on(file.state()).expect("state").identity;
        (identity, HeldReadResource::File(file))
    };
    ApprovedReadTarget::new(
        ResolvedReadTarget {
            canonical_path: canonical,
            identity,
        },
        held,
    )
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn list_call(input_json: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "r-session".to_owned(),
        turn: 1,
        call: "q-call".to_owned(),
        workspaces: vec!["main".to_owned()],
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: Some(Duration::from_secs(10)),
        name: "list_files".to_owned(),
        input_json: input_json.to_owned(),
    }
}

fn path_call(path: &str) -> ToolRoleCall {
    list_call(&serde_json::json!({ "path": path }).to_string())
}

fn built_tool() -> anyhow::Result<Option<(Engine, Component)>> {
    let Some(artifact) = required_component("trogonai-list-files-tool.wasm") else {
        return Ok(None);
    };
    let engine = engine()?;
    let component = load_tool_component(&engine, &artifact)
        .map_err(|error| anyhow::anyhow!("tool component load refused: {error}"))?;
    Ok(Some((engine, component)))
}

async fn run(root: &TempRoot, call: ToolRoleCall) -> anyhow::Result<Option<ToolRoleRun>> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(None);
    };
    Ok(Some(describe_and_call(&engine, &component, root.state(), call).await?))
}

async fn listed(root: &TempRoot, call: ToolRoleCall) -> anyhow::Result<Option<Outcome>> {
    let Some(run) = run(root, call).await? else {
        return Ok(None);
    };
    let outcome = run.outcome.expect("guest call succeeds");
    assert!(!outcome.is_error, "{}", outcome.content);
    Ok(Some(outcome))
}

/// The body the guest answers a correctable call with.
async fn answered(root: &TempRoot, call: ToolRoleCall) -> anyhow::Result<Option<String>> {
    let Some(run) = run(root, call).await? else {
        return Ok(None);
    };
    let outcome = run.outcome.expect("a correctable call is answered");
    assert!(outcome.is_error, "{}", outcome.content);
    Ok(Some(outcome.content))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn an_omitted_path_lists_the_workspace_root_with_each_entry_marked() -> anyhow::Result<()> {
    let root = TempRoot::new("root");
    fs::write(root.path("note.txt"), b"x")?;
    fs::create_dir(root.path("src"))?;
    std::os::unix::fs::symlink("note.txt", root.path("link"))?;

    let Some(outcome) = listed(&root, list_call("{}")).await? else {
        return Ok(());
    };

    assert_eq!(outcome.content, ".:\n- link@\n- note.txt\n- src/\n");
    assert!(outcome.read.is_none() && outcome.coverage.is_none());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn ignored_directories_are_not_listed() -> anyhow::Result<()> {
    let root = TempRoot::new("ignored");
    fs::create_dir(root.path(".git"))?;
    fs::create_dir(root.path("node_modules"))?;
    fs::write(root.path("kept.txt"), b"x")?;

    let Some(outcome) = listed(&root, list_call("{}")).await? else {
        return Ok(());
    };

    assert_eq!(outcome.content, ".:\n- kept.txt\n");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn a_subdirectory_is_headed_with_its_workspace_path() -> anyhow::Result<()> {
    let root = TempRoot::new("nested");
    fs::create_dir_all(root.path("src/core"))?;
    fs::write(root.path("src/core/mod.rs"), b"x")?;

    let Some(outcome) = listed(&root, path_call("./src/core/")).await? else {
        return Ok(());
    };

    assert_eq!(outcome.content, "src/core:\n- mod.rs\n");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn an_empty_directory_says_it_is_empty() -> anyhow::Result<()> {
    let root = TempRoot::new("empty");
    fs::create_dir(root.path("empty"))?;

    let Some(outcome) = listed(&root, path_call("empty")).await? else {
        return Ok(());
    };

    assert_eq!(outcome.content, "empty:\n(empty)\n");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn a_hundred_and_one_visible_entries_show_the_first_hundred() -> anyhow::Result<()> {
    let root = TempRoot::new("hundred");
    root.files("many", 101);

    let Some(outcome) = listed(&root, path_call("many")).await? else {
        return Ok(());
    };

    assert!(!outcome.content.starts_with(SCAN_NOTICE), "{}", outcome.content);
    assert!(outcome.content.contains("- f099.txt\n"), "{}", outcome.content);
    assert!(!outcome.content.contains("- f100.txt\n"), "{}", outcome.content);
    assert!(outcome.content.ends_with(MORE_NOTICE), "{}", outcome.content);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn a_directory_past_the_raw_scan_bound_says_the_scan_was_limited() -> anyhow::Result<()> {
    let root = TempRoot::new("scan");
    root.files("wide", 201);

    let Some(outcome) = listed(&root, path_call("wide")).await? else {
        return Ok(());
    };

    // A cut-short read keeps the directory's order, not name order (the
    // `entries` contract in workspace-files.wit), so no particular file is expected.
    assert!(
        outcome.content.starts_with(&format!("{SCAN_NOTICE}wide:\n")),
        "{}",
        outcome.content
    );
    assert!(outcome.content.ends_with(MORE_NOTICE), "{}", outcome.content);
    Ok(())
}

#[cfg(unix)]
#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn an_entry_whose_contents_cannot_be_read_is_still_listed() -> anyhow::Result<()> {
    let root = TempRoot::new("unreadable");
    fs::create_dir(root.path("restricted"))?;
    fs::write(root.path("restricted/locked.txt"), b"secret")?;
    fs::set_permissions(root.path("restricted/locked.txt"), fs::Permissions::from_mode(0o000))?;

    let outcome = listed(&root, path_call("restricted")).await;
    // Restored before asserting so the fixture can always be removed.
    fs::set_permissions(root.path("restricted/locked.txt"), fs::Permissions::from_mode(0o600))?;

    let Some(outcome) = outcome? else {
        return Ok(());
    };
    assert_eq!(outcome.content, "restricted:\n- locked.txt\n");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn a_child_too_large_to_snapshot_is_still_listed_and_can_itself_be_listed() -> anyhow::Result<()> {
    let root = TempRoot::new("oversized");
    root.files("parent/oversized", 4097);

    let Some(parent) = listed(&root, path_call("parent")).await? else {
        return Ok(());
    };
    assert_eq!(parent.content, "parent:\n- oversized/\n");

    let Some(child) = listed(&root, path_call("parent/oversized")).await? else {
        return Ok(());
    };
    assert!(child.content.starts_with(SCAN_NOTICE), "{}", child.content);
    assert!(child.content.ends_with(MORE_NOTICE), "{}", child.content);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn a_missing_directory_is_answered_with_the_path_that_was_sent() -> anyhow::Result<()> {
    let root = TempRoot::new("missing");

    let Some(body) = answered(&root, path_call("missing")).await? else {
        return Ok(());
    };

    assert_eq!(body, "Unable to resolve list root: missing (FileNotFound)");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn a_blank_path_is_answered_as_an_invalid_path() -> anyhow::Result<()> {
    let root = TempRoot::new("blank");

    let Some(body) = answered(&root, path_call("  ")).await? else {
        return Ok(());
    };

    // The separating space, the two-space path as it was sent, and the space
    // before the reason.
    assert_eq!(body, "Unable to resolve list root:    (InvalidPath)");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn a_file_is_answered_as_not_a_directory() -> anyhow::Result<()> {
    let root = TempRoot::new("file");
    fs::write(root.path("note.txt"), b"x")?;

    let Some(body) = answered(&root, path_call("note.txt")).await? else {
        return Ok(());
    };

    assert_eq!(body, "Unable to open list directory: note.txt (NotDir)");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn a_path_outside_the_workspace_is_denied() -> anyhow::Result<()> {
    let root = TempRoot::new("escape");

    let Some(run) = run(&root, path_call("..")).await? else {
        return Ok(());
    };

    assert!(matches!(run.outcome, Err(CallError::Denied(_))), "{:?}", run.outcome);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn arguments_that_are_not_an_object_are_an_invalid_request() -> anyhow::Result<()> {
    let root = TempRoot::new("malformed");

    let Some(run) = run(&root, list_call("[]")).await? else {
        return Ok(());
    };

    assert!(
        matches!(&run.outcome, Err(CallError::InvalidArguments(reason)) if reason == "list_files arguments must be an object"),
        "{:?}",
        run.outcome
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn the_definition_is_the_native_read_only_listing() -> anyhow::Result<()> {
    let root = TempRoot::new("definition");

    let Some(run) = run(&root, list_call("{}")).await? else {
        return Ok(());
    };

    let definition = run.definition;
    assert_eq!(definition.name, "list_files");
    assert!(matches!(definition.risk, Risk::ReadOnly));
    assert!(matches!(
        definition.permission_target,
        PermissionTarget::PathOptionalExisting
    ));
    assert!(matches!(definition.presentation.activity, ActivityKind::Listing));
    assert_eq!(definition.presentation.action_label, "Listing");
    let schema: serde_json::Value = serde_json::from_str(&definition.input_schema_json)?;
    assert_eq!(
        schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .collect::<Vec<_>>(),
        ["path"]
    );
    assert!(schema.get("required").is_none());
    Ok(())
}

async fn run_in(state: ToolRoleState, call: ToolRoleCall) -> anyhow::Result<Option<ToolRoleRun>> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(None);
    };
    Ok(Some(describe_and_call(&engine, &component, state, call).await?))
}

/// Each spelling of a path outside the workspace that resolves to `outside`.
fn external_spellings(outside: &TempRoot) -> [String; 3] {
    [
        outside.0.display().to_string(),
        "~".to_owned(),
        format!("../{}", outside.name()),
    ]
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn an_approved_directory_outside_the_workspace_is_headed_with_its_canonical_path() -> anyhow::Result<()> {
    let root = TempRoot::new("external-workspace");
    let outside = TempRoot::new("external-home");
    fs::write(outside.path("note.txt"), b"x")?;
    fs::create_dir(outside.path("notes"))?;
    let target = approved(&outside.0);

    for requested in external_spellings(&outside) {
        let Some(run) = run_in(root.lending(&target), path_call(&requested)).await? else {
            return Ok(());
        };

        let outcome = run.outcome.expect("guest call succeeds");
        assert!(!outcome.is_error, "{requested}: {}", outcome.content);
        assert_eq!(
            outcome.content,
            format!("{}:\n- note.txt\n- notes/\n", target.target().canonical_path.display()),
            "{requested}"
        );
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn an_external_directory_with_no_approved_target_is_not_listed() -> anyhow::Result<()> {
    let root = TempRoot::new("unapproved-workspace");
    let outside = TempRoot::new("unapproved-home");
    fs::write(outside.path("never-lent.txt"), b"x")?;

    for requested in external_spellings(&outside) {
        let Some(run) = run_in(root.state(), path_call(&requested)).await? else {
            return Ok(());
        };

        match run.outcome {
            Err(CallError::Denied(_)) => {}
            // `~` is an ordinary directory name inside the workspace, and
            // there is none there.
            Ok(outcome) if requested == "~" => {
                assert_eq!(outcome.content, "Unable to resolve list root: ~ (FileNotFound)");
            }
            other => panic!("{requested} must not be listed: {other:?}"),
        }
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-list-files-tool.wasm")]
#[tokio::test]
async fn an_approved_file_is_answered_as_not_a_directory_by_its_canonical_path() -> anyhow::Result<()> {
    let root = TempRoot::new("file-workspace");
    let outside = TempRoot::new("file-home");
    fs::write(outside.path("note.txt"), b"x")?;
    let target = approved(&outside.path("note.txt"));

    let Some(run) = run_in(
        root.lending(&target),
        path_call(&outside.path("note.txt").display().to_string()),
    )
    .await?
    else {
        return Ok(());
    };

    let outcome = run.outcome.expect("a correctable call is answered");
    assert!(outcome.is_error, "{}", outcome.content);
    assert_eq!(
        outcome.content,
        format!(
            "Unable to open list directory: {} (NotDir)",
            target.target().canonical_path.display()
        )
    );
    Ok(())
}
