//! Guest-driven proof that the `grep_files` and `glob_files` components answer
//! as the native tools do where they used to differ: an approved search root
//! outside the workspace, files the user's global git excludes ignore, and
//! the native glob's modes, file roots, and output.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use support::required_component;
use trogonai_harness_contracts::permission::{ApprovedReadTarget, HeldReadResource, ResolvedReadTarget};
use trogonai_harness_host::{Child, Directory, DirectoryTree, FinalSymlinkPolicy, OpenedRegularFile};
use trogonai_harness_host_native::NativeDirectoryTree;
use trogonai_harness_wasmtime_host::engine;
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::CallError;
use trogonai_harness_wasmtime_host::tool_role::{
    ToolRoleCall, ToolRoleRun, ToolRoleState, describe_and_call, load_tool_component,
};
use trogonai_harness_wasmtime_host::workspace_files::WorkspaceFileLimits;

const GREP: &str = "grep_files";
const GLOB: &str = "glob_files";

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-search-parity-{label}-{stamp}"));
        fs::create_dir_all(path.join("workspace")).expect("temporary root");
        fs::create_dir_all(path.join("outside")).expect("outside root");
        Self(fs::canonicalize(path).expect("canonical root"))
    }

    fn workspace(&self) -> PathBuf {
        self.0.join("workspace")
    }

    fn outside(&self) -> PathBuf {
        self.0.join("outside")
    }

    fn write(&self, path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(path, text).expect("file");
    }

    fn state(&self) -> ToolRoleState {
        let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
        state.files.admit("main", self.workspace()).expect("workspace admitted");
        state
    }

    /// The workspace, and one approved search root outside it.
    fn lending(&self, target: &ApprovedReadTarget) -> ToolRoleState {
        let mut state = self.state();
        state
            .files
            .admit_search_target("external-0", target)
            .expect("approved search root admitted");
        state
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The target as the core hands it over once policy approved it: the object
/// at the canonical path, opened without following a link, with its path and
/// identity read from that same open resource.
fn approved(path: &Path) -> ApprovedReadTarget {
    let canonical = fs::canonicalize(path).expect("canonical path");
    let root = block_on(NativeDirectoryTree::new().root()).expect("root");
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

fn call(name: &str, input_json: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "r-session".to_owned(),
        turn: 1,
        call: "q-call".to_owned(),
        workspaces: vec!["main".to_owned(), "external-0".to_owned()],
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: Some(Duration::from_secs(10)),
        name: name.to_owned(),
        input_json: input_json.to_owned(),
    }
}

/// Runs one call in `state`, or `None` when the component is not built.
async fn run(state: ToolRoleState, name: &str, input_json: &str) -> Option<ToolRoleRun> {
    let artifact = if name == GREP {
        "trogonai-grep-tool.wasm"
    } else {
        "trogonai-glob-tool.wasm"
    };
    let path = required_component(artifact)?;
    let engine = engine().expect("engine");
    let component = load_tool_component(&engine, &path).expect("component loads");
    Some(
        describe_and_call(&engine, &component, state, call(name, input_json))
            .await
            .expect("the call runs"),
    )
}

fn content(run: ToolRoleRun) -> String {
    let outcome = run.outcome.expect("the call succeeds");
    assert!(!outcome.is_error, "{}", outcome.content);
    outcome.content
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn glob_counts_matching_paths_in_the_native_words() {
    let root = TempRoot::new("count");
    root.write(&root.workspace().join("src/a.rs"), "");
    root.write(&root.workspace().join("src/deep/b.rs"), "");
    root.write(&root.workspace().join("src/c.txt"), "");

    let Some(counted) = run(root.state(), GLOB, r#"{"pattern":"**/*.rs","mode":"count"}"#).await else {
        return;
    };
    assert_eq!(content(counted), "[glob] count 2 matches for **/*.rs\n");

    let none = run(root.state(), GLOB, r#"{"pattern":"*.zig","mode":"count"}"#)
        .await
        .expect("built");
    assert_eq!(content(none), "[glob] count 0 matches for *.zig\n");

    let refused = run(root.state(), GLOB, r#"{"pattern":"*","mode":"files_with_matches"}"#)
        .await
        .expect("built");
    match refused.outcome.expect_err("an unknown mode is refused") {
        CallError::InvalidArguments(message) => {
            assert_eq!(message, "glob_files field \"mode\" must be one of matches, count")
        }
        other => panic!("{other:?}"),
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_glob_given_a_file_matches_that_file_by_its_name() {
    let root = TempRoot::new("file");
    root.write(&root.workspace().join("src/a.rs"), "");

    let Some(hit) = run(root.state(), GLOB, r#"{"pattern":"*.rs","path":"src/a.rs"}"#).await else {
        return;
    };
    assert_eq!(content(hit), "[glob] 1 matches for *.rs\n - src/a.rs\n");

    let miss = run(root.state(), GLOB, r#"{"pattern":"*.zig","path":"src/a.rs"}"#)
        .await
        .expect("built");
    assert_eq!(content(miss), "[glob] no matches for *.zig\n");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_glob_whose_fixed_prefix_names_nothing_matches_nothing() {
    let root = TempRoot::new("base");
    root.write(&root.workspace().join("src/a.rs"), "");

    let Some(walked) = run(root.state(), GLOB, r#"{"pattern":"src/*.rs"}"#).await else {
        return;
    };
    assert_eq!(content(walked), "[glob] 1 matches for src/*.rs\n - src/a.rs\n");

    let absent = run(root.state(), GLOB, r#"{"pattern":"missing/*.rs"}"#)
        .await
        .expect("built");
    assert_eq!(content(absent), "[glob] no matches for missing/*.rs\n");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn an_approved_external_directory_is_searched_and_named_by_its_canonical_path() {
    let root = TempRoot::new("external-dir");
    root.write(&root.workspace().join("inside.txt"), "needle inside\n");
    root.write(&root.outside().join("top.txt"), "needle top\n");
    root.write(&root.outside().join("below/child.txt"), "needle child\n");
    let outside = root.outside();
    let shown = outside.display();

    let Some(grep) = run(
        root.lending(&approved(&outside)),
        GREP,
        &format!(r#"{{"pattern":"needle","path":"{shown}"}}"#),
    )
    .await
    else {
        return;
    };
    let text = content(grep);
    assert!(
        text.contains(&format!(" - {shown}/below/child.txt:1: needle child\n")),
        "{text}"
    );
    assert!(text.contains(&format!(" - {shown}/top.txt:1: needle top\n")), "{text}");
    assert!(!text.contains("inside"), "{text}");

    let glob = run(
        root.lending(&approved(&outside)),
        GLOB,
        &format!(r#"{{"pattern":"below/*.txt","path":"{shown}"}}"#),
    )
    .await
    .expect("built");
    assert_eq!(
        content(glob),
        format!("[glob] 1 matches for below/*.txt\n - {shown}/below/child.txt\n")
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn an_approved_external_file_is_searched_alone() {
    let root = TempRoot::new("external-file");
    let file = root.outside().join("one.txt");
    root.write(&file, "needle one\n");
    root.write(&root.outside().join("two.txt"), "needle two\n");
    let shown = file.display();

    let Some(grep) = run(
        root.lending(&approved(&file)),
        GREP,
        &format!(r#"{{"pattern":"needle","path":"{shown}"}}"#),
    )
    .await
    else {
        return;
    };
    let text = content(grep);
    assert!(text.contains(&format!(" - {shown}:1: needle one\n")), "{text}");
    assert!(!text.contains("two"), "{text}");

    let glob = run(
        root.lending(&approved(&file)),
        GLOB,
        &format!(r#"{{"pattern":"*.txt","path":"{shown}"}}"#),
    )
    .await
    .expect("built");
    assert_eq!(content(glob), format!("[glob] 1 matches for *.txt\n - {shown}\n"));
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn an_external_path_with_no_approved_target_stays_refused() {
    let root = TempRoot::new("external-unapproved");
    root.write(&root.outside().join("top.txt"), "needle\n");
    let shown = root.outside().display().to_string();

    for name in [GREP, GLOB] {
        let pattern = if name == GREP { "needle" } else { "*" };
        let Some(refused) = run(
            root.state(),
            name,
            &format!(r#"{{"pattern":"{pattern}","path":"{shown}"}}"#),
        )
        .await
        else {
            return;
        };
        assert!(
            matches!(refused.outcome, Err(CallError::Denied(_))),
            "{name}: {:?}",
            refused.outcome
        );
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_file_the_users_global_excludes_file_ignores_is_left_out() {
    let root = TempRoot::new("global-ignore");
    let workspace = root.workspace();
    for directory in [".git/objects", ".git/refs"] {
        fs::create_dir_all(workspace.join(directory)).expect("git directory");
    }
    fs::write(workspace.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    root.write(&workspace.join("kept.txt"), "needle\n");
    root.write(&workspace.join("notes.swp"), "needle\n");
    let home = root.0.join("home");
    root.write(
        &home.join(".gitconfig"),
        "[core]\n\texcludesFile = ~/.gitignore_global\n",
    );
    root.write(&home.join(".gitignore_global"), "*.swp\n");
    let at_home = || {
        let mut state = root.state();
        state.files.set_search_home(Some(home.clone()));
        state
    };

    let Some(grep) = run(at_home(), GREP, r#"{"pattern":"needle"}"#).await else {
        return;
    };
    let text = content(grep);
    assert!(text.contains("kept.txt:1: needle"), "{text}");
    assert!(!text.contains("notes.swp"), "{text}");

    let glob = run(at_home(), GLOB, r#"{"pattern":"*"}"#).await.expect("built");
    assert_eq!(content(glob), "[glob] 1 matches for *\n - kept.txt\n");

    let homeless = run(root.state(), GLOB, r#"{"pattern":"*"}"#).await.expect("built");
    assert!(content(homeless).contains(" - notes.swp\n"));
}
