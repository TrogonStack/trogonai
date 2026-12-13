//! Guest-driven coverage for the active `workspace-mutation-tool` role, built
//! as `write_file` and `edit_file`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::os::unix::fs::symlink;
use support::required_component;
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallError, FileMutation, HostEffect, HostReplayPolicy, PermissionTarget, Risk,
};
use trogonai_harness_wasmtime_host::tool_role::{
    ToolRoleCall, ToolRoleRun, ToolRoleState, describe_and_call, load_tool_component,
};
use trogonai_harness_wasmtime_host::workspace_files::{MutationKind, MutationPreview, WorkspaceFileLimits};
use trogonai_harness_wasmtime_host::{INTERRUPTED, ResourceBudget, engine};
use wasmtime::Engine;
use wasmtime::component::Component;

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-mutation-tool-{label}-{stamp}"));
        fs::create_dir_all(path.join("workspace")).expect("temporary root");
        Self(path)
    }

    fn workspace(&self) -> PathBuf {
        self.0.join("workspace")
    }

    fn path(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.workspace().join(relative)
    }

    fn outside(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.0.join(relative)
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        fs::write(path, text).expect("file");
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.path(relative)).expect("file")
    }

    fn admitted(&self) -> ToolRoleState {
        let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
        state.files.admit("main", self.workspace()).expect("workspace admitted");
        state
    }

    fn approving(&self) -> ToolRoleState {
        self.admitted().with_mutation_policy(|_| true)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const WRITE: &str = "write_file";
const EDIT: &str = "edit_file";

fn call(name: &str, input_json: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "r-session".to_owned(),
        turn: 1,
        call: "q-call".to_owned(),
        workspaces: vec!["main".to_owned()],
        max_input_bytes: 64 * 1024,
        max_result_bytes: 1024 * 1024,
        deadline_after: Some(Duration::from_secs(10)),
        name: name.to_owned(),
        input_json: input_json.to_owned(),
    }
}

fn artifact(name: &str) -> &'static str {
    match name {
        WRITE => "trogonai-write-tool.wasm",
        _ => "trogonai-edit-tool.wasm",
    }
}

fn built(name: &str) -> anyhow::Result<Option<(Engine, Component)>> {
    let Some(path) = required_component(artifact(name)) else {
        return Ok(None);
    };
    let engine = engine()?;
    let component =
        load_tool_component(&engine, &path).map_err(|error| anyhow::anyhow!("tool component load refused: {error}"))?;
    Ok(Some((engine, component)))
}

async fn run(name: &str, state: ToolRoleState, input_json: &str) -> anyhow::Result<Option<ToolRoleRun>> {
    let Some((engine, component)) = built(name)? else {
        return Ok(None);
    };
    Ok(Some(
        describe_and_call(&engine, &component, state, call(name, input_json)).await?,
    ))
}

fn recording(
    previews: &Arc<Mutex<Vec<MutationPreview>>>,
    allow: bool,
) -> impl Fn(&MutationPreview) -> bool + Send + Sync + 'static {
    let previews = Arc::clone(previews);
    move |preview| {
        previews.lock().expect("previews").push(preview.clone());
        allow
    }
}

fn success(run: &ToolRoleRun) -> &str {
    let outcome = run.outcome.as_ref().expect("the call succeeds");
    assert!(!outcome.is_error);
    &outcome.content
}

fn failure(run: ToolRoleRun) -> CallError {
    run.outcome.expect_err("the guest must refuse this call")
}

fn assert_released(run: &ToolRoleRun) {
    assert_eq!(run.state.files.open_file_count(), 0);
    assert_eq!(run.state.files.staged_change_count(), 0);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn the_write_and_edit_roles_describe_the_native_tool_contracts() -> anyhow::Result<()> {
    for name in [WRITE, EDIT] {
        let root = TempRoot::new("describe");
        let Some(described) = run(
            name,
            root.approving(),
            r#"{"path":"x","content":"","old_string":"a","new_string":"b"}"#,
        )
        .await?
        else {
            return Ok(());
        };
        let definition = described.definition;
        assert_eq!(definition.name, name);
        assert!(matches!(definition.risk, Risk::Irreversible));
        assert!(matches!(definition.approval_policy, ApprovalPolicy::Standard));
        assert!(definition.requires_approval && !definition.runs_in_parallel);
        assert!(definition.available && !definition.provider_executed);
        let policy = definition
            .execution_policy
            .expect("a mutation declares its execution policy");
        assert!(matches!(policy.effect, HostEffect::Write));
        assert!(matches!(policy.replay, HostReplayPolicy::Never));
        let schema: serde_json::Value = serde_json::from_str(&definition.input_schema_json)?;
        if name == WRITE {
            assert!(matches!(
                definition.permission_target,
                PermissionTarget::PathCreateParent
            ));
            assert!(matches!(definition.file_mutation, Some(FileMutation::Write)));
            assert!(matches!(definition.presentation.activity, ActivityKind::Write));
            assert_eq!(schema["required"], serde_json::json!(["path", "content"]));
        } else {
            assert!(matches!(
                definition.permission_target,
                PermissionTarget::PathExistingParent
            ));
            assert!(matches!(definition.file_mutation, Some(FileMutation::Edit)));
            assert!(matches!(definition.presentation.activity, ActivityKind::Edit));
            assert_eq!(schema["required"], serde_json::json!(["path"]));
            assert_eq!(
                schema["properties"]["edits"]["items"]["required"],
                serde_json::json!(["old_string", "new_string"])
            );
        }
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_write_creates_a_file_and_its_missing_parents_after_the_host_approves() -> anyhow::Result<()> {
    let root = TempRoot::new("create");
    let previews = Arc::default();
    let state = root.admitted().with_mutation_policy(recording(&previews, true));
    let Some(done) = run(WRITE, state, r#"{"path":"a/b/new.txt","content":"hello"}"#).await? else {
        return Ok(());
    };
    assert!(success(&done).contains("a/b/new.txt"));
    assert_eq!(done.outcome.as_ref().expect("ok").touched_paths, ["a/b/new.txt"]);
    assert_eq!(root.read("a/b/new.txt"), "hello");
    assert_released(&done);

    let previews = previews.lock().expect("previews");
    let kinds: Vec<_> = previews.iter().map(|preview| preview.kind).collect();
    assert_eq!(kinds, [MutationKind::CreateDirectory, MutationKind::Create]);
    assert!(previews[1].diff.contains("5 bytes"), "{}", previews[1].diff);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_write_replaces_an_existing_file_only_as_a_replace_of_what_it_saw() -> anyhow::Result<()> {
    let root = TempRoot::new("overwrite");
    root.write("note.txt", "old");
    let previews = Arc::default();
    let state = root.admitted().with_mutation_policy(recording(&previews, true));
    let Some(done) = run(WRITE, state, r#"{"path":"note.txt","content":"new"}"#).await? else {
        return Ok(());
    };
    success(&done);
    assert_eq!(root.read("note.txt"), "new");
    assert_released(&done);
    let previews = previews.lock().expect("previews");
    assert_eq!(previews.len(), 1);
    assert_eq!(previews[0].kind, MutationKind::Replace);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_edit_replaces_exactly_one_occurrence() -> anyhow::Result<()> {
    let root = TempRoot::new("edit");
    root.write("src/lib.rs", "fn one() {}\nfn two() {}\n");
    let Some(done) = run(
        EDIT,
        root.approving(),
        r#"{"path":"src/lib.rs","old_string":"fn two","new_string":"fn second"}"#,
    )
    .await?
    else {
        return Ok(());
    };
    success(&done);
    assert_eq!(root.read("src/lib.rs"), "fn one() {}\nfn second() {}\n");
    assert_released(&done);

    for (text, old, message) in [
        ("a a", "a", "not unique"),
        ("abc", "zzz", "not found"),
        ("abc", "", "not found"),
        ("abc", "abc", "identical"),
    ] {
        root.write("e.txt", text);
        let new = if old == "abc" { "abc" } else { "x" };
        let input = serde_json::json!({"path": "e.txt", "old_string": old, "new_string": new});
        let refused = run(EDIT, root.approving(), &input.to_string()).await?.expect("built");
        match failure(refused) {
            CallError::Failed(found) => assert!(found.contains(message), "{found}"),
            other => panic!("expected a failure containing {message}: {other:?}"),
        }
        assert_eq!(root.read("e.txt"), text);
    }

    let missing = run(
        EDIT,
        root.approving(),
        r#"{"path":"gone.txt","old_string":"a","new_string":"b"}"#,
    )
    .await?
    .expect("built");
    assert!(matches!(failure(missing), CallError::Failed(_)));
    assert!(!root.path("gone.txt").exists());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn edits_apply_in_order_or_leave_the_file_alone() -> anyhow::Result<()> {
    let root = TempRoot::new("edits");
    root.write("src/lib.rs", "fn one() {}\nfn two() {}\n");
    let Some(done) = run(
        EDIT,
        root.approving(),
        r#"{"path":"src/lib.rs","edits":[{"old_string":"fn one","new_string":"fn first"},{"old_string":"fn first() {}\nfn two","new_string":"fn first() {}\nfn second"}]}"#,
    )
    .await?
    else {
        return Ok(());
    };
    success(&done);
    assert_eq!(root.read("src/lib.rs"), "fn first() {}\nfn second() {}\n");
    assert_released(&done);

    let refused = run(
        EDIT,
        root.approving(),
        r#"{"path":"src/lib.rs","edits":[{"old_string":"fn first","new_string":"fn one"},{"old_string":"missing","new_string":"x"}]}"#,
    )
    .await?
    .expect("built");
    match failure(refused) {
        CallError::Failed(found) => assert_eq!(
            found,
            "edit_file failed: edits[1]: old_string not found in file; no edits were applied"
        ),
        other => panic!("expected the second edit to be named: {other:?}"),
    }
    assert_eq!(root.read("src/lib.rs"), "fn first() {}\nfn second() {}\n");
    Ok(())
}

#[cfg(unix)]
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn escaped_and_symlinked_paths_are_refused_and_nothing_outside_changes() -> anyhow::Result<()> {
    let root = TempRoot::new("escape");
    fs::write(root.outside("secret.txt"), "outside")?;
    fs::create_dir_all(root.outside("elsewhere"))?;
    symlink(root.outside("secret.txt"), root.path("leaf-link"))?;
    symlink(root.outside("elsewhere"), root.path("dir-link"))?;

    for (name, input) in [
        (WRITE, r#"{"path":"../secret.txt","content":"pwned"}"#),
        (WRITE, r#"{"path":"/etc/trogonai-never","content":"pwned"}"#),
        (WRITE, r#"{"path":"leaf-link","content":"pwned"}"#),
        (WRITE, r#"{"path":"dir-link/new.txt","content":"pwned"}"#),
        (
            EDIT,
            r#"{"path":"leaf-link","old_string":"outside","new_string":"pwned"}"#,
        ),
        (
            EDIT,
            r#"{"path":"../secret.txt","old_string":"outside","new_string":"pwned"}"#,
        ),
    ] {
        let Some(refused) = run(name, root.approving(), input).await? else {
            return Ok(());
        };
        assert_released(&refused);
        assert!(
            matches!(failure(refused), CallError::Denied(_) | CallError::Failed(_)),
            "{input}"
        );
        assert_eq!(fs::read_to_string(root.outside("secret.txt"))?, "outside");
        assert!(!root.outside("elsewhere/new.txt").exists());
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_file_changed_after_it_was_read_is_a_conflict_not_an_overwrite() -> anyhow::Result<()> {
    let root = TempRoot::new("stale");
    root.write("note.txt", "one two");
    let racing = root.path("note.txt");
    let state = root.admitted().with_mutation_policy(move |_| {
        fs::write(&racing, "someone else wrote this").expect("racing write");
        true
    });
    let Some(refused) = run(
        EDIT,
        state,
        r#"{"path":"note.txt","old_string":"two","new_string":"2"}"#,
    )
    .await?
    else {
        return Ok(());
    };
    assert_released(&refused);
    match failure(refused) {
        CallError::Failed(message) => assert!(message.contains("changed"), "{message}"),
        other => panic!("a stale revision must be a conflict: {other:?}"),
    }
    assert_eq!(root.read("note.txt"), "someone else wrote this");

    let racing = root.path("note.txt");
    let state = root.admitted().with_mutation_policy(move |_| {
        fs::write(&racing, "again").expect("racing write");
        true
    });
    let refused = run(WRITE, state, r#"{"path":"note.txt","content":"mine"}"#)
        .await?
        .expect("built");
    assert!(matches!(failure(refused), CallError::Failed(_)));
    assert_eq!(root.read("note.txt"), "again");

    let racing = root.path("fresh.txt");
    let state = root.admitted().with_mutation_policy(move |_| {
        fs::write(&racing, "created first").expect("racing create");
        true
    });
    let refused = run(WRITE, state, r#"{"path":"fresh.txt","content":"mine"}"#)
        .await?
        .expect("built");
    assert!(matches!(failure(refused), CallError::Failed(_)));
    assert_eq!(root.read("fresh.txt"), "created first");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_commit_the_host_did_not_authorize_never_reaches_the_disk() -> anyhow::Result<()> {
    let root = TempRoot::new("denied");
    root.write("note.txt", "keep");
    let previews = Arc::default();
    for (name, input) in [
        (WRITE, r#"{"path":"note.txt","content":"clobber"}"#),
        (WRITE, r#"{"path":"made/new.txt","content":"clobber"}"#),
        (
            EDIT,
            r#"{"path":"note.txt","old_string":"keep","new_string":"clobber"}"#,
        ),
    ] {
        let state = root.admitted().with_mutation_policy(recording(&previews, false));
        let Some(denied) = run(name, state, input).await? else {
            return Ok(());
        };
        assert_released(&denied);
        assert!(matches!(failure(denied), CallError::Denied(_)), "{input}");
    }
    assert_eq!(root.read("note.txt"), "keep");
    assert!(!root.path("made").exists());
    assert!(!previews.lock().expect("previews").is_empty());

    let default_state = run(WRITE, root.admitted(), r#"{"path":"note.txt","content":"x"}"#)
        .await?
        .expect("built");
    assert!(
        matches!(failure(default_state), CallError::Denied(_)),
        "a store with no policy must deny"
    );
    assert_eq!(root.read("note.txt"), "keep");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn the_host_authorizes_the_exact_content_it_was_shown() -> anyhow::Result<()> {
    let root = TempRoot::new("preview");
    let previews = Arc::default();
    let Some(done) = run(
        WRITE,
        root.admitted().with_mutation_policy(recording(&previews, true)),
        r#"{"path":"a.txt","content":"alpha"}"#,
    )
    .await?
    else {
        return Ok(());
    };
    success(&done);
    let other = TempRoot::new("preview-other");
    let other_previews = Arc::default();
    run(
        WRITE,
        other.admitted().with_mutation_policy(recording(&other_previews, true)),
        r#"{"path":"a.txt","content":"bravo"}"#,
    )
    .await?
    .expect("built");
    let first = previews.lock().expect("previews")[0].diff.clone();
    let second = other_previews.lock().expect("previews")[0].diff.clone();
    assert_ne!(first, second, "the preview must bind to the content");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn malformed_arguments_and_foreign_tool_names_are_refused() -> anyhow::Result<()> {
    let root = TempRoot::new("arguments");
    let Some((engine, component)) = built(WRITE)? else {
        return Ok(());
    };
    for input in [
        "{",
        "{}",
        r#"{"path":"x"}"#,
        r#"{"content":"x"}"#,
        r#"{"path":"","content":"x"}"#,
        r#"{"path":1,"content":"x"}"#,
    ] {
        let run = describe_and_call(&engine, &component, root.approving(), call(WRITE, input)).await?;
        assert!(matches!(failure(run), CallError::InvalidArguments(_)), "{input}");
    }
    let run = describe_and_call(
        &engine,
        &component,
        root.approving(),
        call(EDIT, r#"{"path":"x","content":"y"}"#),
    )
    .await?;
    assert!(matches!(failure(run), CallError::Unsupported(_)));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_cancelled_invocation_changes_nothing() -> anyhow::Result<()> {
    let root = TempRoot::new("cancel");
    root.write("a.txt", "keep");
    for (name, input) in [
        (WRITE, r#"{"path":"a.txt","content":"x"}"#),
        (EDIT, r#"{"path":"a.txt","old_string":"keep","new_string":"x"}"#),
    ] {
        let Some((engine, component)) = built(name)? else {
            return Ok(());
        };
        let state = root.approving();
        state.cancellation().cancel();
        let run = describe_and_call(&engine, &component, state, call(name, input)).await?;
        assert_released(&run);
        assert!(matches!(failure(run), CallError::Cancelled), "{name}");
        assert_eq!(root.read("a.txt"), "keep");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn an_interrupted_store_fails_the_call_and_the_host_stays_usable() -> anyhow::Result<()> {
    let root = TempRoot::new("interrupt");
    root.write("a.txt", "keep");
    let Some((engine, component)) = built(WRITE)? else {
        return Ok(());
    };
    let state = root.approving();
    state.interruption().interrupt();
    let error = describe_and_call(
        &engine,
        &component,
        state,
        call(WRITE, r#"{"path":"a.txt","content":"x"}"#),
    )
    .await
    .err()
    .expect("an interrupted call must fail");
    assert!(format!("{error:#}").contains(INTERRUPTED), "{error:#}");
    assert_eq!(root.read("a.txt"), "keep");

    let fresh = describe_and_call(
        &engine,
        &component,
        root.approving(),
        call(WRITE, r#"{"path":"a.txt","content":"x"}"#),
    )
    .await?;
    success(&fresh);
    assert_eq!(root.read("a.txt"), "x");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_guest_that_cannot_grow_inside_its_budget_traps_and_the_host_stays_usable() -> anyhow::Result<()> {
    let root = TempRoot::new("budget");
    root.write("a.txt", "keep");
    let Some((engine, component)) = built(WRITE)? else {
        return Ok(());
    };
    let below_initial = ResourceBudget {
        memory_bytes: 64 * 1024,
        ..ResourceBudget::default()
    };
    describe_and_call(
        &engine,
        &component,
        root.approving().with_budget(below_initial),
        call(WRITE, r#"{"path":"a.txt","content":"x"}"#),
    )
    .await
    .err()
    .expect("a budget below the guest's initial memory must refuse to instantiate");
    assert_eq!(root.read("a.txt"), "keep");

    let fresh = describe_and_call(
        &engine,
        &component,
        root.approving(),
        call(WRITE, r#"{"path":"a.txt","content":"x"}"#),
    )
    .await?;
    success(&fresh);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built mutation tool components")]
#[tokio::test]
async fn a_write_over_the_host_ceiling_is_refused_and_nothing_is_staged() -> anyhow::Result<()> {
    let root = TempRoot::new("ceiling");
    // One byte past the native preparation's 16 MiB bound, which the host's
    // default staging ceiling now matches.
    let content = "x".repeat(16 * 1024 * 1024 + 1);
    let input = serde_json::json!({"path": "big.txt", "content": content}).to_string();
    let Some((engine, component)) = built(WRITE)? else {
        return Ok(());
    };
    let mut request = call(WRITE, &input);
    request.max_input_bytes = 32 * 1024 * 1024;
    let run = describe_and_call(&engine, &component, root.approving(), request).await?;
    assert_released(&run);
    assert!(matches!(failure(run), CallError::Failed(_)));
    assert!(!root.path("big.txt").exists());
    Ok(())
}
