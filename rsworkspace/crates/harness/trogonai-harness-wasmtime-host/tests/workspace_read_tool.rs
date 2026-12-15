//! Guest-driven coverage for the active `workspace-read-tool` role.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::sync::Arc;
use support::required_component;

use futures_executor::block_on;
use trogonai_harness_contracts::permission::{ApprovedReadTarget, HeldReadResource, ResolvedReadTarget};
use trogonai_harness_host::{Child, Directory, DirectoryTree, FinalSymlinkPolicy, OpenedRegularFile};
use trogonai_harness_host_native::NativeDirectoryTree;
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::{
    CallError, Outcome, ReadCoverage,
};
use trogonai_harness_wasmtime_host::tool_role::{
    ToolRoleCall, ToolRoleRun, ToolRoleState, describe_and_call, load_tool_component,
};
use trogonai_harness_wasmtime_host::workspace_files::WorkspaceFileLimits;
use trogonai_harness_wasmtime_host::{INTERRUPTED, ResourceBudget, engine};
use wasmtime::Engine;
use wasmtime::component::Component;

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-workspace-read-tool-{label}-{stamp}"));
        fs::create_dir(&path).expect("temporary root");
        Self(path)
    }

    fn path(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.0.join(relative)
    }

    fn state(&self, limits: WorkspaceFileLimits) -> ToolRoleState {
        let mut state = ToolRoleState::new(limits);
        state.files.admit("main", &self.0).expect("workspace admitted");
        state
    }
}

fn call(name: &str, input_json: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "r-session".to_owned(),
        turn: 1,
        call: "q-call".to_owned(),
        workspaces: vec!["main".to_owned()],
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: Some(Duration::from_secs(5)),
        name: name.to_owned(),
        input_json: input_json.to_owned(),
    }
}

fn read_call(path: &str) -> ToolRoleCall {
    call("read_file", &format!(r#"{{"path":"{path}"}}"#))
}

fn built_tool() -> anyhow::Result<Option<(Engine, Component)>> {
    let Some(artifact) = required_component("trogonai-workspace-read-tool.wasm") else {
        return Ok(None);
    };
    let engine = engine()?;
    let component = load_tool_component(&engine, &artifact)
        .map_err(|error| anyhow::anyhow!("tool component load refused: {error}"))?;
    Ok(Some((engine, component)))
}

async fn run(
    engine: &Engine,
    component: &Component,
    state: ToolRoleState,
    call: ToolRoleCall,
) -> anyhow::Result<ToolRoleRun> {
    describe_and_call(engine, component, state, call).await
}

fn wat_component(root: &TempRoot, name: &str, text: &str) -> anyhow::Result<PathBuf> {
    let path = root.path(name);
    fs::write(&path, wat::parse_str(text)?)?;
    Ok(path)
}

fn failure(run: ToolRoleRun) -> CallError {
    run.outcome.expect_err("the guest must refuse this call")
}

/// The body the guest answers a correctable call with.
fn refusal(run: ToolRoleRun) -> String {
    let outcome = run.outcome.expect("a correctable call is answered");
    assert!(outcome.is_error, "{}", outcome.content);
    assert!(outcome.read.is_none(), "a refusal records no read");
    outcome.content
}

/// What a whole one-line file reads as.
fn one_line(path: &str, line: &str) -> String {
    format!("<path>{path}</path>\n<content>\n1: {line}\n</content>")
}

fn digest(bytes: &[u8]) -> Vec<u8> {
    trogonai_harness_types::ContentHash::of(bytes).as_bytes().to_vec()
}

async fn read(root: &TempRoot, call: ToolRoleCall) -> anyhow::Result<Option<Outcome>> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(None);
    };
    let run = run(&engine, &component, root.state(WorkspaceFileLimits::default()), call).await?;
    Ok(Some(run.outcome.expect("guest call succeeds")))
}

impl TempRoot {
    /// The workspace, and the one approved target outside it lent as well.
    fn lending(&self, target: &ApprovedReadTarget) -> ToolRoleState {
        let mut state = self.state(WorkspaceFileLimits::default());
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

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn built_workspace_read_tool_reads_an_admitted_file() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("read");
    fs::write(root.path("note.txt"), b"hello from the role guest")?;

    let run = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("note.txt"),
    )
    .await?;

    assert_eq!(run.definition.name, "read_file");
    let outcome = run.outcome.expect("guest call succeeds");
    assert!(!outcome.is_error);
    assert_eq!(outcome.content, one_line("note.txt", "hello from the role guest"));
    assert_eq!(outcome.coverage, Some(ReadCoverage::FileShown));
    let read = outcome.read.expect("file read evidence");
    assert_eq!(read.path, "note.txt");
    assert_eq!(read.content_hash.sha256, digest(b"hello from the role guest"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn built_workspace_read_tool_refuses_an_escaped_path() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("escape");
    fs::write(root.path("note.txt"), b"inside")?;

    let run = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("../outside.txt"),
    )
    .await?;

    match failure(run) {
        CallError::Denied(_) => {}
        other => panic!("an escaped path must be denied: {other:?}"),
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_file_larger_than_one_host_read_window_is_shown_whole_with_its_full_hash() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("windows");
    let content: String = (1..=300).map(|n| format!("line {n}\n")).collect();
    fs::write(root.path("long.txt"), &content)?;
    let limits = WorkspaceFileLimits {
        read_bytes: 1000,
        ..WorkspaceFileLimits::default()
    };

    let run = run(&engine, &component, root.state(limits), read_call("long.txt")).await?;

    let outcome = run.outcome.expect("guest call succeeds");
    assert!(outcome.content.contains("\n300: line 300\n"), "{}", outcome.content);
    assert_eq!(outcome.coverage, Some(ReadCoverage::FileShown));
    assert_eq!(
        outcome.read.expect("evidence").content_hash.sha256,
        digest(content.as_bytes())
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_file_over_the_snapshot_ceiling_reads_as_a_capped_prefix() -> anyhow::Result<()> {
    const SNAPSHOT: usize = 10 * 1024 * 1024;
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("oversize");
    let content = b"x\n".repeat(SNAPSHOT / 2 + 8);
    fs::write(root.path("big.txt"), &content)?;
    // The host hashes the whole file around every window, so this read is the
    // slow one; the deadline is there to bound a hang, not this.
    let mut call = read_call("big.txt");
    call.deadline_after = Some(Duration::from_secs(120));

    let run = run(&engine, &component, root.state(WorkspaceFileLimits::default()), call).await?;

    assert_eq!(run.state.files.open_file_count(), 0);
    let outcome = run.outcome.expect("an oversize file is read, not refused");
    assert!(!outcome.is_error);
    assert_eq!(outcome.coverage, Some(ReadCoverage::Partial));
    assert!(
        outcome.content.contains("file snapshot was capped before EOF."),
        "{}",
        outcome.content
    );
    assert_eq!(
        outcome.read.expect("evidence").content_hash.sha256,
        digest(&content[..SNAPSHOT]),
        "the digest covers the snapshot and nothing past it"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_read_is_clipped_to_fit_the_invocation_result_limit() -> anyhow::Result<()> {
    let root = TempRoot::new("result-limit");
    let content: String = (1..=200).map(|n| format!("{n:03} {}\n", "y".repeat(36))).collect();
    fs::write(root.path("note.txt"), &content)?;
    let mut limited = read_call("note.txt");
    limited.max_result_bytes = 2048;

    let Some(outcome) = read(&root, limited).await? else {
        return Ok(());
    };

    assert!(!outcome.is_error);
    assert!(outcome.content.len() <= 2048, "{}", outcome.content.len());
    assert!(
        outcome.content.contains("use start_line/line_count to read more."),
        "{}",
        outcome.content
    );
    assert_eq!(outcome.coverage, Some(ReadCoverage::FileHashed));
    assert_eq!(
        outcome.read.expect("evidence").content_hash.sha256,
        digest(content.as_bytes()),
        "the digest is of the file, not of what fit"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_window_shows_the_lines_asked_for_under_their_own_numbers() -> anyhow::Result<()> {
    let root = TempRoot::new("window");
    fs::write(root.path("note.txt"), "one\ntwo\nthree\nfour\n")?;

    let Some(outcome) = read(
        &root,
        call("read_file", r#"{"path":"note.txt","start_line":2,"line_count":2}"#),
    )
    .await?
    else {
        return Ok(());
    };

    assert_eq!(
        outcome.content,
        "<path>note.txt</path>\n<content>\n2: two\n3: three\n... [showing 2 of 4 lines; use start_line/line_count to read more.]\n</content>"
    );
    assert_eq!(outcome.coverage, Some(ReadCoverage::FileHashed));
    assert!(outcome.read.is_some());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_window_past_the_end_says_how_long_the_file_is() -> anyhow::Result<()> {
    let root = TempRoot::new("past-end");
    fs::write(root.path("note.txt"), "one\ntwo\n")?;

    let Some(outcome) = read(&root, call("read_file", r#"{"path":"note.txt","start_line":9}"#)).await? else {
        return Ok(());
    };

    assert!(
        outcome
            .content
            .contains("[start_line 9 is beyond end of file; total lines 2]"),
        "{}",
        outcome.content
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_start_line_of_zero_is_answered_so_the_model_can_correct_it() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("zero");
    fs::write(root.path("note.txt"), "one\n")?;

    let run = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        call("read_file", r#"{"path":"note.txt","start_line":0}"#),
    )
    .await?;

    assert_eq!(
        refusal(run),
        r#"read_file field "start_line" must be a positive integer"#
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_missing_file_is_answered_with_the_path_that_was_wrong() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("missing");

    let run = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("missing.txt"),
    )
    .await?;

    let body: serde_json::Value = serde_json::from_str(&refusal(run))?;
    assert_eq!(body["error"]["details"]["error"], "FileNotFound", "{body}");
    assert_eq!(body["error"]["details"]["path"], "missing.txt", "{body}");
    assert_eq!(body["error"]["details"]["field"], "path", "{body}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_directory_is_answered_as_not_a_regular_file() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("directory");
    fs::create_dir(root.path("src"))?;

    let run = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("src"),
    )
    .await?;

    let body = refusal(run);
    assert!(body.contains("NotRegularFile"), "{body}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_binary_file_is_named_and_sized_without_its_bytes() -> anyhow::Result<()> {
    let root = TempRoot::new("binary");
    fs::write(root.path("blob.bin"), [0xff_u8, 0xfe, 0xfd, 0, 1, 2, 3, 4])?;

    let Some(outcome) = read(&root, read_call("blob.bin")).await? else {
        return Ok(());
    };

    assert_eq!(
        outcome.content,
        "<path>blob.bin</path>\n<content>binary or non-utf8 file omitted (8 bytes)</content>"
    );
    assert_eq!(outcome.coverage, Some(ReadCoverage::Partial));
    assert!(outcome.read.is_none(), "nothing of the file was read");
    assert!(outcome.images.is_empty());
    Ok(())
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01";

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_whole_image_is_attached_as_its_raw_bytes() -> anyhow::Result<()> {
    let root = TempRoot::new("image");
    fs::write(root.path("shot.png"), PNG)?;

    let Some(outcome) = read(&root, read_call("shot.png")).await? else {
        return Ok(());
    };

    assert_eq!(
        outcome.content,
        format!(
            "<path>shot.png</path>\n<content>image attached (image/png, {} bytes)</content>",
            PNG.len()
        )
    );
    assert_eq!(outcome.images.len(), 1);
    assert_eq!(outcome.images[0].media_type, "image/png");
    assert_eq!(outcome.images[0].data, PNG);
    assert_eq!(outcome.coverage, Some(ReadCoverage::FileShown));
    assert_eq!(outcome.read.expect("evidence").content_hash.sha256, digest(PNG));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn an_image_asked_for_by_lines_is_not_attached() -> anyhow::Result<()> {
    let root = TempRoot::new("image-window");
    fs::write(root.path("shot.png"), PNG)?;

    let Some(outcome) = read(&root, call("read_file", r#"{"path":"shot.png","start_line":1}"#)).await? else {
        return Ok(());
    };

    assert!(outcome.images.is_empty());
    assert!(
        outcome.content.contains("binary or non-utf8 file omitted"),
        "{}",
        outcome.content
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn an_image_larger_than_the_result_limit_is_named_but_not_attached() -> anyhow::Result<()> {
    let root = TempRoot::new("image-budget");
    let mut image = PNG.to_vec();
    image.resize(4096, 0);
    fs::write(root.path("shot.png"), &image)?;
    let mut limited = read_call("shot.png");
    limited.max_result_bytes = 2048;

    let Some(outcome) = read(&root, limited).await? else {
        return Ok(());
    };

    assert!(outcome.images.is_empty());
    assert!(
        outcome.content.contains("image not attached: image/png is 4096 bytes"),
        "{}",
        outcome.content
    );
    assert_eq!(outcome.coverage, Some(ReadCoverage::Partial));
    assert!(outcome.read.is_none());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn the_definition_offers_the_native_arguments() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("definition");
    fs::write(root.path("note.txt"), "one\n")?;

    let run = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("note.txt"),
    )
    .await?;

    let schema: serde_json::Value = serde_json::from_str(&run.definition.input_schema_json)?;
    assert_eq!(
        schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .collect::<Vec<_>>(),
        ["path", "start_line", "line_count"]
    );
    assert!(schema.get("additionalProperties").is_none());
    let description = &run.definition.description;
    assert!(
        description.contains("external") && description.contains("subject to permission policy"),
        "{description}"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_request_for_another_tool_is_unsupported_even_with_valid_authority() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("authority");
    fs::write(root.path("note.txt"), b"inside")?;

    let run = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        call("write_file", r#"{"path":"note.txt"}"#),
    )
    .await?;

    match failure(run) {
        CallError::Unsupported(_) => {}
        other => panic!("a foreign tool name must be unsupported: {other:?}"),
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn the_guest_releases_its_file_handles_after_success_and_after_refusal() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("drop");
    fs::write(root.path("note.txt"), b"inside")?;
    fs::write(root.path("binary.bin"), [0xff_u8, 0xfe, 0xfd])?;

    for (path, succeeds) in [
        ("note.txt", true),
        ("binary.bin", true),
        ("missing.txt", true),
        ("../outside.txt", false),
    ] {
        let run = run(
            &engine,
            &component,
            root.state(WorkspaceFileLimits::default()),
            read_call(path),
        )
        .await?;
        assert_eq!(run.outcome.is_ok(), succeeds, "{path}");
        assert_eq!(run.state.files.open_file_count(), 0, "{path} left a handle open");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_cancelled_invocation_reaches_the_guest_as_cancelled() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("cancel");
    fs::write(root.path("note.txt"), b"inside")?;
    let state = root.state(WorkspaceFileLimits::default());
    state.cancellation().cancel();

    let run = run(&engine, &component, state, read_call("note.txt")).await?;

    assert_eq!(run.state.files.open_file_count(), 0);
    assert!(matches!(failure(run), CallError::Cancelled));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn an_interrupted_store_fails_the_call_and_the_host_stays_usable() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("interrupt");
    fs::write(root.path("note.txt"), b"inside")?;
    let state = root.state(WorkspaceFileLimits::default());
    state.interruption().interrupt();

    let error = run(&engine, &component, state, read_call("note.txt"))
        .await
        .err()
        .expect("an interrupted call must fail");
    assert!(format!("{error:#}").contains(INTERRUPTED), "{error:#}");

    let fresh = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("note.txt"),
    )
    .await?;
    assert_eq!(
        fresh.outcome.expect("fresh store reads").content,
        one_line("note.txt", "inside")
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_guest_that_cannot_grow_inside_its_budget_traps_and_the_host_stays_usable() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("budget");
    fs::write(root.path("note.txt"), b"inside")?;
    fs::write(root.path("large.txt"), vec![b'y'; 900 * 1024])?;

    let initial_memory = ResourceBudget {
        memory_bytes: 17 * 65_536,
        ..ResourceBudget::default()
    };
    let error = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()).with_budget(initial_memory),
        read_call("large.txt"),
    )
    .await
    .err()
    .expect("a guest that cannot grow past its initial memory must trap, not panic");
    assert!(!format!("{error:#}").is_empty());

    let below_initial = ResourceBudget {
        memory_bytes: 64 * 1024,
        ..ResourceBudget::default()
    };
    run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()).with_budget(below_initial),
        read_call("note.txt"),
    )
    .await
    .err()
    .expect("a budget below the guest's initial memory must refuse to instantiate");

    let fresh = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("large.txt"),
    )
    .await?;
    let outcome = fresh.outcome.expect("fresh store reads");
    assert!(!outcome.is_error);
    assert_eq!(
        outcome.read.expect("evidence").content_hash.sha256,
        digest(&vec![b'y'; 900 * 1024])
    );
    Ok(())
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        error_string_comparison,
        reason = "the refusal message names the forbidden import and is the contract under test"
    )
)]
fn a_tool_component_importing_filesystem_is_refused_at_load() -> anyhow::Result<()> {
    let root = TempRoot::new("denied");
    let path = wat_component(
        &root,
        "filesystem.wasm",
        r#"(component (import "wasi:filesystem/types@0.3.0" (instance)))"#,
    )?;

    let error = load_tool_component(&engine()?, &path).expect_err("refused");

    let message = error.to_string();
    assert!(message.contains("forbidden"), "{message}");
    assert!(message.contains("wasi:filesystem/types@0.3.0"), "{message}");
    Ok(())
}

#[tokio::test]
async fn a_tool_component_importing_an_unprovided_interface_fails_to_instantiate() -> anyhow::Result<()> {
    let root = TempRoot::new("unprovided");
    let path = wat_component(
        &root,
        "unprovided.wasm",
        r#"(component (import "example:missing/sockets@0.1.0" (instance
            (export "connect" (func))
        )))"#,
    )?;
    let engine = engine()?;
    let component = load_tool_component(&engine, &path)?;

    let error = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("note.txt"),
    )
    .await
    .err()
    .expect("an unlinked import must not instantiate");

    assert!(
        format!("{error:#}").contains("example:missing/sockets@0.1.0"),
        "{error:#}"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn a_guest_that_traps_while_instantiating_is_an_error_and_the_host_stays_usable() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("trap");
    fs::write(root.path("note.txt"), b"inside")?;
    let trapping = wat_component(
        &root,
        "trap.wasm",
        r#"(component
            (core module $m (func $boom unreachable) (start $boom))
            (core instance (instantiate $m))
        )"#,
    )?;
    let trapping = load_tool_component(&engine, &trapping)?;

    let error = run(
        &engine,
        &trapping,
        root.state(WorkspaceFileLimits::default()),
        read_call("note.txt"),
    )
    .await
    .err()
    .expect("a trapping guest must surface an error");
    assert!(!format!("{error:#}").is_empty());

    let fresh = run(
        &engine,
        &component,
        root.state(WorkspaceFileLimits::default()),
        read_call("note.txt"),
    )
    .await?;
    assert_eq!(
        fresh.outcome.expect("fresh store reads").content,
        one_line("note.txt", "inside")
    );
    Ok(())
}

/// Each spelling of a path outside the workspace that resolves to `file`.
fn external_spellings(outside: &TempRoot, file: &str) -> [String; 3] {
    [
        outside.path(file).display().to_string(),
        format!("~/{file}"),
        format!("../{}/{file}", outside.name()),
    ]
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn an_approved_file_outside_the_workspace_is_read_under_its_canonical_path() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("external-workspace");
    let outside = TempRoot::new("external-home");
    fs::write(outside.path("note.txt"), b"outside the workspace")?;
    let target = approved(&outside.path("note.txt"));
    let canonical = target.target().canonical_path.display().to_string();

    // The core resolved each spelling to the same file and approved it; the
    // guest is lent that file whatever the request said.
    for requested in external_spellings(&outside, "note.txt") {
        let run = run(&engine, &component, root.lending(&target), read_call(&requested)).await?;

        let outcome = run.outcome.expect("guest call succeeds");
        assert!(!outcome.is_error, "{requested}: {}", outcome.content);
        assert_eq!(
            outcome.content,
            one_line(&canonical, "outside the workspace"),
            "{requested}"
        );
        assert_eq!(outcome.read.expect("file read evidence").path, canonical, "{requested}");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn an_external_path_with_no_approved_target_is_not_read() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("unapproved-workspace");
    let outside = TempRoot::new("unapproved-home");
    fs::write(outside.path("note.txt"), b"never lent")?;

    for requested in external_spellings(&outside, "note.txt") {
        let run = run(
            &engine,
            &component,
            root.state(WorkspaceFileLimits::default()),
            read_call(&requested),
        )
        .await?;

        match run.outcome {
            // An absolute path or an escape leaves the root and is a denial.
            Err(CallError::Denied(_)) => {}
            // `~` is an ordinary directory name inside the workspace, and
            // there is none there.
            Ok(outcome) if requested.starts_with('~') => {
                assert!(outcome.is_error, "{requested}: {}", outcome.content);
                assert!(
                    outcome.content.contains(r#""error":"FileNotFound""#),
                    "{requested}: {}",
                    outcome.content
                );
            }
            other => panic!("{requested} must not be read: {other:?}"),
        }
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn an_approved_file_lends_nothing_beside_it() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("beside-workspace");
    let outside = TempRoot::new("beside-home");
    fs::write(outside.path("note.txt"), b"approved")?;
    fs::write(outside.path("secret.txt"), b"not approved")?;
    let target = approved(&outside.path("note.txt"));

    // The guest is told the approved file; a path the guest builds itself is
    // the workspace's to resolve, and the workspace refuses it.
    let run = run(
        &engine,
        &component,
        root.lending(&target),
        read_call(&outside.path("secret.txt").display().to_string()),
    )
    .await?;

    let outcome = run.outcome.expect("the approved file is what is read");
    assert!(!outcome.content.contains("not approved"), "{}", outcome.content);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "needs trogonai-workspace-read-tool.wasm")]
#[tokio::test]
async fn an_approved_directory_is_answered_as_not_a_regular_file_by_its_canonical_path() -> anyhow::Result<()> {
    let Some((engine, component)) = built_tool()? else {
        return Ok(());
    };
    let root = TempRoot::new("directory-workspace");
    let outside = TempRoot::new("directory-home");
    let target = approved(&outside.0);

    let run = run(
        &engine,
        &component,
        root.lending(&target),
        read_call(&outside.0.display().to_string()),
    )
    .await?;

    let body = refusal(run);
    assert!(body.contains(r#""error":"NotRegularFile""#), "{body}");
    assert!(
        body.contains(&format!(r#""path":"{}""#, target.target().canonical_path.display())),
        "{body}"
    );
    Ok(())
}
