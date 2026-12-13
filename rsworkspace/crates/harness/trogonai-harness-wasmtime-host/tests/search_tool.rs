//! Guest-driven coverage for the active `search-tool` role, built as
//! `grep_files` and `glob_files`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use support::required_component;
use trogonai_harness_wasmtime_host::tool_role::bindings::trogonstack::trogonai_tool::types::{
    ApprovalPolicy, CallError, PermissionTarget, Risk,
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
        let path = std::env::temp_dir().join(format!("trogonai-search-tool-{label}-{stamp}"));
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

    fn state(&self) -> ToolRoleState {
        let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
        state.files.admit("main", self.workspace()).expect("workspace admitted");
        state
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const GREP: &str = "grep_files";
const GLOB: &str = "glob_files";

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
        GREP => "trogonai-grep-tool.wasm",
        _ => "trogonai-glob-tool.wasm",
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

async fn search(root: &TempRoot, name: &str, input_json: &str) -> anyhow::Result<Option<ToolRoleRun>> {
    let Some((engine, component)) = built(name)? else {
        return Ok(None);
    };
    Ok(Some(
        describe_and_call(&engine, &component, root.state(), call(name, input_json)).await?,
    ))
}

fn content(run: ToolRoleRun) -> String {
    let outcome = run.outcome.expect("the call succeeds");
    assert!(!outcome.is_error);
    assert!(outcome.read.is_none(), "a search proves no file was read whole");
    outcome.content
}

fn failure(run: ToolRoleRun) -> CallError {
    run.outcome.expect_err("the guest must refuse this call")
}

fn cursor_of(text: &str) -> String {
    let start = text.find("cursor \"").expect("a cursor") + "cursor \"".len();
    let end = start + text[start..].find('"').expect("closing quote");
    text[start..end].to_owned()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_page_that_drops_context_warns_the_caller() -> anyhow::Result<()> {
    let root = TempRoot::new("context-byte-limit");
    root.write("a.txt", &format!("{}\nhit\n{}\n", "a".repeat(64), "b".repeat(64)));
    let Some((engine, component)) = built(GREP)? else {
        return Ok(());
    };
    let mut state = root.state();
    state.files = state.files.with_search_limits(
        trogonai_harness_wasmtime_host::workspace_search::WorkspaceSearchLimits {
            page_bytes: 80,
            ..Default::default()
        },
    );
    let result = describe_and_call(
        &engine,
        &component,
        state,
        call(GREP, r#"{"pattern":"hit","context_lines":1}"#),
    )
    .await?;
    let text = content(result);
    assert!(text.contains("results may be incomplete"), "{text}");
    assert!(text.contains("a.txt:2: hit"), "{text}");
    assert!(!text.contains("more matches available"), "{text}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn the_grep_and_glob_roles_describe_the_native_tool_contracts() -> anyhow::Result<()> {
    for name in [GREP, GLOB] {
        let Some(run) = search(&TempRoot::new("describe"), name, r#"{"pattern":"x"}"#).await? else {
            return Ok(());
        };
        let definition = run.definition;
        assert_eq!(definition.name, name);
        assert!(matches!(definition.risk, Risk::ReadOnly));
        assert!(matches!(definition.approval_policy, ApprovalPolicy::Standard));
        assert!(matches!(
            definition.permission_target,
            PermissionTarget::PathOptionalExisting
        ));
        assert!(definition.requires_approval && !definition.runs_in_parallel);
        let schema: serde_json::Value = serde_json::from_str(&definition.input_schema_json)?;
        assert_eq!(schema["required"], serde_json::json!(["pattern"]));
        let properties = schema["properties"].as_object().expect("properties");
        let shaping = ["offset", "context_lines"];
        for field in shaping {
            assert_eq!(properties.contains_key(field), name == GREP, "{name} {field}");
        }
        if name == GREP {
            assert_eq!(
                properties["mode"]["enum"],
                serde_json::json!(["matches", "files_with_matches", "count"])
            );
        } else {
            // glob_files is the native tool's, word for word.
            assert_eq!(
                definition.description,
                trogonai_harness_tool_text::GLOB_FILES_DESCRIPTION
            );
            assert_eq!(
                definition.input_schema_json,
                trogonai_harness_tool_text::GLOB_FILES_SCHEMA
            );
        }
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn grep_finds_literal_and_regular_expression_matches_with_their_lines() -> anyhow::Result<()> {
    let root = TempRoot::new("grep");
    root.write("src/a.rs", "fn one() {}\nlet Needle = 1;\n");
    root.write("src/b.txt", "needle_7 here\nnothing\n");

    let Some(run) = search(&root, GREP, r#"{"pattern":"Needle"}"#).await? else {
        return Ok(());
    };
    assert_eq!(run.state.files.open_file_count(), 0);
    let text = content(run);
    assert!(text.contains("src/a.rs:2: let Needle = 1;"), "{text}");
    assert!(!text.contains("b.txt"), "{text}");
    assert!(text.contains("[grep] 1 matches for Needle\n"), "{text}");

    let folded = search(&root, GREP, r#"{"pattern":"needle","case_insensitive":true}"#)
        .await?
        .expect("built");
    let text = content(folded);
    assert!(text.contains("a.rs:2") && text.contains("b.txt:1"), "{text}");

    let regex = search(&root, GREP, r#"{"pattern":"needle_\\d","regex":true}"#)
        .await?
        .expect("built");
    let text = content(regex);
    assert!(text.contains("src/b.txt:1: needle_7 here"), "{text}");

    let filtered = search(
        &root,
        GREP,
        r#"{"pattern":"needle","case_insensitive":true,"include":"*.rs","path":"src"}"#,
    )
    .await?
    .expect("built");
    let text = content(filtered);
    assert!(text.contains("a.rs") && !text.contains("b.txt"), "{text}");

    let none = search(&root, GREP, r#"{"pattern":"absent"}"#).await?.expect("built");
    assert!(content(none).contains("[grep] no matches for absent"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn glob_lists_matching_paths_and_honors_ignore_rules() -> anyhow::Result<()> {
    let root = TempRoot::new("glob");
    root.write("src/a.rs", "");
    root.write("src/deep/b.rs", "");
    root.write("src/c.txt", "");
    root.write("node_modules/pkg/d.rs", "");

    let Some(run) = search(&root, GLOB, r#"{"pattern":"**/*.rs"}"#).await? else {
        return Ok(());
    };
    let text = content(run);
    assert!(
        text.contains("src/a.rs\n") && text.contains("src/deep/b.rs\n"),
        "{text}"
    );
    assert!(!text.contains("c.txt") && !text.contains("node_modules"), "{text}");
    assert_eq!(text, "[glob] 2 matches for **/*.rs\n - src/a.rs\n - src/deep/b.rs\n");

    let scoped = search(&root, GLOB, r#"{"pattern":"*.rs","path":"src/deep"}"#)
        .await?
        .expect("built");
    let text = content(scoped);
    assert!(text.contains("src/deep/b.rs\n") && !text.contains("src/a.rs"), "{text}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn an_escaped_root_or_a_link_out_of_the_workspace_is_refused() -> anyhow::Result<()> {
    let root = TempRoot::new("escape");
    root.write("inside.txt", "inside marker\n");
    fs::create_dir_all(root.outside("secret"))?;
    fs::write(root.outside("secret/key.txt"), "outside marker\n")?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.outside("secret"), root.path("link"))?;
        std::os::unix::fs::symlink(root.outside("secret/key.txt"), root.path("key-link.txt"))?;
    }

    for name in [GREP, GLOB] {
        let pattern = if name == GREP { "marker" } else { "**/*" };
        for path in ["../secret", "/etc", "link"] {
            let Some(run) = search(&root, name, &format!(r#"{{"pattern":"{pattern}","path":"{path}"}}"#)).await? else {
                return Ok(());
            };
            match failure(run) {
                CallError::Denied(_) => {}
                other => panic!("{name} over {path} must be denied: {other:?}"),
            }
        }
    }

    let run = search(&root, GREP, r#"{"pattern":"marker"}"#).await?.expect("built");
    assert_eq!(run.state.files.open_file_count(), 0);
    let text = content(run);
    assert!(text.contains("inside.txt:1"), "{text}");
    assert!(!text.contains("outside marker") && !text.contains("secret"), "{text}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn results_beyond_the_page_are_never_reported_as_complete() -> anyhow::Result<()> {
    let root = TempRoot::new("pages");
    for n in 0..5 {
        root.write(&format!("f{n}.txt"), "hit\n");
    }

    let Some(first) = search(&root, GREP, r#"{"pattern":"hit","head_limit":2}"#).await? else {
        return Ok(());
    };
    let first = content(first);
    assert_eq!(first.matches(".txt:1: hit").count(), 2, "{first}");
    assert!(first.contains("(showing 1-2 of 5)"), "{first}");
    assert!(
        first.contains("... more matches available; use offset 2 to continue, or pass cursor"),
        "{first}"
    );

    let cursor = cursor_of(&first);
    let second = search(
        &root,
        GREP,
        &format!(r#"{{"pattern":"hit","head_limit":2,"cursor":"{cursor}"}}"#),
    )
    .await?
    .expect("built");
    let second = content(second);
    assert!(second.contains("(showing 3-4 of 5)"), "{second}");
    assert!(second.contains("more matches available"), "{second}");
    assert!(!first.contains("f2.txt") || !second.contains("f0.txt"), "{second}");

    let cursor = cursor_of(&second);
    let last = search(
        &root,
        GREP,
        &format!(r#"{{"pattern":"hit","head_limit":2,"cursor":"{cursor}"}}"#),
    )
    .await?
    .expect("built");
    let last = content(last);
    assert_eq!(last.matches(".txt:1: hit").count(), 1, "{last}");
    assert!(last.contains("(showing 5-5 of 5)"), "{last}");
    assert!(!last.contains("more matches available"), "{last}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn the_host_page_ceiling_and_the_result_limit_hold_whatever_the_request_asks() -> anyhow::Result<()> {
    let root = TempRoot::new("caps");
    for n in 0..250 {
        root.write(&format!("d/f{n:03}.txt"), "");
    }
    let Some(run) = search(&root, GLOB, r#"{"pattern":"**/*.txt"}"#).await? else {
        return Ok(());
    };
    let text = content(run);
    // The native listing holds 100 paths and says it was cut short.
    assert_eq!(text.matches("\n - d/").count(), 100, "{text}");
    assert!(text.ends_with("... truncated to first 100 matches\n"), "{text}");

    let Some((engine, component)) = built(GLOB)? else {
        return Ok(());
    };
    let mut small = call(GLOB, r#"{"pattern":"**/*.txt"}"#);
    small.max_result_bytes = 1024;
    let run = describe_and_call(&engine, &component, root.state(), small).await?;
    let text = content(run);
    assert!(text.len() <= 1024, "{} bytes", text.len());
    assert!(text.contains("... truncated to first"), "{text}");

    let mut tiny = call(GLOB, r#"{"pattern":"**/*.txt"}"#);
    tiny.max_result_bytes = 100;
    let run = describe_and_call(&engine, &component, root.state(), tiny).await?;
    assert!(matches!(failure(run), CallError::Failed(_)));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_cursor_from_another_search_or_a_forged_one_is_refused() -> anyhow::Result<()> {
    let root = TempRoot::new("cursor");
    for n in 0..4 {
        root.write(&format!("f{n}.txt"), "hit other\n");
    }
    let Some(first) = search(&root, GREP, r#"{"pattern":"hit","head_limit":1}"#).await? else {
        return Ok(());
    };
    let cursor = cursor_of(&content(first));

    for input in [
        format!(r#"{{"pattern":"other","head_limit":1,"cursor":"{cursor}"}}"#),
        format!(r#"{{"pattern":"hit","head_limit":1,"include":"*.rs","cursor":"{cursor}"}}"#),
        format!(r#"{{"pattern":"hit","head_limit":1,"case_insensitive":true,"cursor":"{cursor}"}}"#),
        r#"{"pattern":"hit","cursor":"s1.1.deadbeef.cafe"}"#.to_owned(),
        r#"{"pattern":"hit","cursor":"nonsense"}"#.to_owned(),
    ] {
        let run = search(&root, GREP, &input).await?.expect("built");
        match failure(run) {
            CallError::InvalidArguments(message) => {
                assert!(message.contains("cursor"), "{message}");
            }
            other => panic!("a foreign cursor must be refused: {other:?} for {input}"),
        }
    }

    let run = search(
        &root,
        GREP,
        &format!(r#"{{"pattern":"hit","head_limit":1,"cursor":"{cursor}"}}"#),
    )
    .await?
    .expect("built");
    assert!(run.outcome.is_ok(), "the minting search still accepts its cursor");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn malformed_arguments_and_foreign_tool_names_are_refused() -> anyhow::Result<()> {
    let root = TempRoot::new("arguments");
    let Some((engine, component)) = built(GREP)? else {
        return Ok(());
    };
    for input in [
        "{",
        "{}",
        r#"{"pattern":""}"#,
        r#"{"pattern":"x","path":""}"#,
        r#"{"pattern":"x","head_limit":0}"#,
        r#"{"pattern":"x","regex":"yes"}"#,
    ] {
        let run = describe_and_call(&engine, &component, root.state(), call(GREP, input)).await?;
        assert!(matches!(failure(run), CallError::InvalidArguments(_)), "{input}");
    }

    let bad_regex = describe_and_call(
        &engine,
        &component,
        root.state(),
        call(GREP, r#"{"pattern":"(","regex":true}"#),
    )
    .await?;
    assert!(matches!(failure(bad_regex), CallError::InvalidArguments(_)));

    let run = describe_and_call(&engine, &component, root.state(), call(GLOB, r#"{"pattern":"*"}"#)).await?;
    assert!(matches!(failure(run), CallError::Unsupported(_)));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_cancelled_invocation_reaches_the_guest_as_cancelled() -> anyhow::Result<()> {
    let root = TempRoot::new("cancel");
    root.write("a.txt", "hit\n");
    for name in [GREP, GLOB] {
        let Some((engine, component)) = built(name)? else {
            return Ok(());
        };
        let state = root.state();
        state.cancellation().cancel();
        let pattern = if name == GREP { "hit" } else { "*" };
        let run = describe_and_call(
            &engine,
            &component,
            state,
            call(name, &format!(r#"{{"pattern":"{pattern}"}}"#)),
        )
        .await?;
        assert_eq!(run.state.files.open_file_count(), 0);
        assert!(matches!(failure(run), CallError::Cancelled), "{name}");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn an_interrupted_store_fails_the_call_and_the_host_stays_usable() -> anyhow::Result<()> {
    let root = TempRoot::new("interrupt");
    root.write("a.txt", "hit\n");
    let Some((engine, component)) = built(GREP)? else {
        return Ok(());
    };
    let state = root.state();
    state.interruption().interrupt();
    let error = describe_and_call(&engine, &component, state, call(GREP, r#"{"pattern":"hit"}"#))
        .await
        .err()
        .expect("an interrupted call must fail");
    assert!(format!("{error:#}").contains(INTERRUPTED), "{error:#}");

    let fresh = describe_and_call(&engine, &component, root.state(), call(GREP, r#"{"pattern":"hit"}"#)).await?;
    assert!(content(fresh).contains("a.txt:1: hit"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_guest_that_cannot_grow_inside_its_budget_traps_and_the_host_stays_usable() -> anyhow::Result<()> {
    let root = TempRoot::new("budget");
    root.write("a.txt", "hit\n");
    let Some((engine, component)) = built(GREP)? else {
        return Ok(());
    };
    let below_initial = ResourceBudget {
        memory_bytes: 64 * 1024,
        ..ResourceBudget::default()
    };
    describe_and_call(
        &engine,
        &component,
        root.state().with_budget(below_initial),
        call(GREP, r#"{"pattern":"hit"}"#),
    )
    .await
    .err()
    .expect("a budget below the guest's initial memory must refuse to instantiate");

    let fresh = describe_and_call(&engine, &component, root.state(), call(GREP, r#"{"pattern":"hit"}"#)).await?;
    assert!(content(fresh).contains("a.txt:1: hit"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn the_read_role_still_runs_beside_world_detection() -> anyhow::Result<()> {
    let Some(read) = required_component("trogonai-workspace-read-tool.wasm") else {
        return Ok(());
    };
    let engine = engine()?;
    let component = load_tool_component(&engine, &read)?;
    let root = TempRoot::new("world");
    let run = describe_and_call(
        &engine,
        &component,
        root.state(),
        call("read_file", r#"{"path":"missing.txt"}"#),
    )
    .await?;
    assert_eq!(run.definition.name, "read_file");
    Ok(())
}

fn lettered(lines: usize) -> String {
    (1..=lines).map(|n| format!("line{n}\n")).collect()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn files_with_matches_lists_each_file_once_and_pages_by_offset() -> anyhow::Result<()> {
    let root = TempRoot::new("files-mode");
    root.write("a.txt", "hit\nhit\nhit\n");
    root.write("b.txt", "hit\n");
    root.write("c.txt", "hit\n");
    root.write("d.txt", "miss\n");

    let Some(run) = search(&root, GREP, r#"{"pattern":"hit","mode":"files_with_matches"}"#).await? else {
        return Ok(());
    };
    let text = content(run);
    assert!(text.contains("[grep] 3 files with matches for hit\n"), "{text}");
    for file in ["a.txt", "b.txt", "c.txt"] {
        assert_eq!(text.matches(&format!(" - {file}\n")).count(), 1, "{text}");
    }
    assert!(!text.contains("d.txt") && !text.contains(":1:"), "{text}");

    let paged = search(
        &root,
        GREP,
        r#"{"pattern":"hit","mode":"files_with_matches","head_limit":2}"#,
    )
    .await?
    .expect("built");
    let first = content(paged);
    assert!(first.contains("(showing 1-2 of 3)"), "{first}");
    assert!(
        first.contains("... more files available; use offset 2 to continue"),
        "{first}"
    );

    let rest = search(
        &root,
        GREP,
        r#"{"pattern":"hit","mode":"files_with_matches","head_limit":2,"offset":2}"#,
    )
    .await?
    .expect("built");
    let rest = content(rest);
    assert!(rest.contains("(showing 3-3 of 3)"), "{rest}");
    assert_eq!(rest.matches("\n - ").count() + usize::from(rest.starts_with(" - ")), 1);
    assert!(!rest.contains("more files available"), "{rest}");

    let none = search(&root, GREP, r#"{"pattern":"absent","mode":"files_with_matches"}"#)
        .await?
        .expect("built");
    assert!(content(none).contains("[grep] no files with matches for absent"));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn count_reports_lines_and_files_without_listing_matches() -> anyhow::Result<()> {
    let root = TempRoot::new("count-mode");
    root.write("a.txt", "hit\nhit\nmiss\n");
    root.write("b.txt", "hit\n");

    let Some(run) = search(&root, GREP, r#"{"pattern":"hit","mode":"count"}"#).await? else {
        return Ok(());
    };
    let text = content(run);
    assert_eq!(text, "[grep] count 3 matching lines in 2 files for hit\n", "{text}");

    let none = search(&root, GREP, r#"{"pattern":"absent","mode":"count","head_limit":1}"#)
        .await?
        .expect("built");
    assert_eq!(content(none), "[grep] count 0 matching lines in 0 files for absent\n");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn offset_skips_results_and_reports_a_page_past_the_end() -> anyhow::Result<()> {
    let root = TempRoot::new("offset");
    for n in 0..5 {
        root.write(&format!("f{n}.txt"), "hit\n");
    }
    let Some(run) = search(&root, GREP, r#"{"pattern":"hit","offset":3}"#).await? else {
        return Ok(());
    };
    let text = content(run);
    assert!(text.contains("(showing 4-5 of 5)"), "{text}");
    assert!(
        text.contains("f3.txt:1: hit") && text.contains("f4.txt:1: hit"),
        "{text}"
    );
    assert!(!text.contains("f2.txt"), "{text}");

    let beyond = search(&root, GREP, r#"{"pattern":"hit","offset":9}"#)
        .await?
        .expect("built");
    assert!(content(beyond).contains("[grep] no matches for hit at offset 5 (5 total matches)"),);

    let first = search(&root, GREP, r#"{"pattern":"hit","head_limit":2}"#)
        .await?
        .expect("built");
    let cursor = cursor_of(&content(first));
    let both = search(
        &root,
        GREP,
        &format!(r#"{{"pattern":"hit","offset":1,"cursor":"{cursor}"}}"#),
    )
    .await?
    .expect("built");
    assert!(matches!(failure(both), CallError::InvalidArguments(_)));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn context_lines_surround_matches_and_are_capped() -> anyhow::Result<()> {
    let root = TempRoot::new("context");
    root.write("a.txt", &lettered(20));
    root.write("b.txt", "first hit\nsecond\nthird\n");

    let Some(run) = search(&root, GREP, r#"{"pattern":"line10","context_lines":2,"path":"a.txt"}"#).await? else {
        return Ok(());
    };
    let text = content(run);
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle} in {text}"));
    assert!(
        at("a.txt:8- line8") < at("a.txt:9- line9")
            && at("a.txt:9- line9") < at(" - a.txt:10: line10")
            && at(" - a.txt:10: line10") < at("a.txt:11- line11")
            && at("a.txt:11- line11") < at("a.txt:12- line12"),
        "{text}"
    );
    assert!(!text.contains("line7") && !text.contains("line13"), "{text}");

    let capped = search(&root, GREP, r#"{"pattern":"line10","context_lines":50,"path":"a.txt"}"#)
        .await?
        .expect("built");
    let text = content(capped);
    assert!(
        text.contains("a.txt:5- line5") && text.contains("a.txt:15- line15"),
        "{text}"
    );
    assert!(!text.contains("line4\n") && !text.contains("line16"), "{text}");

    let edge = search(
        &root,
        GREP,
        r#"{"pattern":"first hit","context_lines":3,"path":"b.txt"}"#,
    )
    .await?
    .expect("built");
    let text = content(edge);
    assert!(
        text.starts_with(
            "[grep] 1 matches for first hit\n - b.txt:1: first hit\n   b.txt:2- second\n   b.txt:3- third\n"
        ),
        "{text}"
    );

    let ignored = search(
        &root,
        GREP,
        r#"{"pattern":"line10","context_lines":2,"mode":"files_with_matches"}"#,
    )
    .await?
    .expect("built");
    let text = content(ignored);
    assert!(!text.contains("line9") && text.contains(" - a.txt\n"), "{text}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn matches_with_overlapping_context_show_each_line_once_as_grep_c_does() -> anyhow::Result<()> {
    let root = TempRoot::new("context-overlap");
    root.write(
        "a.txt",
        "one\ntwo\nhit three\nfour\nhit five\nsix\nseven\neight\nnine\nten\nhit eleven\ntwelve\n",
    );

    let Some(run) = search(&root, GREP, r#"{"pattern":"hit","context_lines":2,"path":"a.txt"}"#).await? else {
        return Ok(());
    };
    // Line 4 sits in the context of both nearby matches, and line 5 in the
    // context of line 3: each appears once, a match line as a match, and
    // lines stay in file order. Line 8 is in neither window, so the third
    // match's context starts after it.
    assert_eq!(
        content(run),
        concat!(
            "[grep] 3 matches for hit\n",
            "   a.txt:1- one\n",
            "   a.txt:2- two\n",
            " - a.txt:3: hit three\n",
            "   a.txt:4- four\n",
            " - a.txt:5: hit five\n",
            "   a.txt:6- six\n",
            "   a.txt:7- seven\n",
            "   a.txt:9- nine\n",
            "   a.txt:10- ten\n",
            " - a.txt:11: hit eleven\n",
            "   a.txt:12- twelve\n",
        )
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn a_cursor_is_bound_to_the_mode_and_the_context_it_was_minted_for() -> anyhow::Result<()> {
    let root = TempRoot::new("rebinding");
    for n in 0..4 {
        root.write(&format!("f{n}.txt"), "hit\nafter\n");
    }
    let Some(minted) = search(&root, GREP, r#"{"pattern":"hit","head_limit":1}"#).await? else {
        return Ok(());
    };
    let cursor = cursor_of(&content(minted));

    for rebound in [
        r#""mode":"files_with_matches""#,
        r#""mode":"count""#,
        r#""context_lines":1"#,
    ] {
        let run = search(
            &root,
            GREP,
            &format!(r#"{{"pattern":"hit","head_limit":1,{rebound},"cursor":"{cursor}"}}"#),
        )
        .await?
        .expect("built");
        match failure(run) {
            CallError::InvalidArguments(message) => {
                assert!(message.contains("cursor"), "{message}");
            }
            other => panic!("a cursor replayed with {rebound} must be refused: {other:?}"),
        }
    }

    let with_context = search(&root, GREP, r#"{"pattern":"hit","head_limit":1,"context_lines":1}"#)
        .await?
        .expect("built");
    let context_cursor = cursor_of(&content(with_context));
    for rebound in [r#""context_lines":0"#, r#""context_lines":2"#] {
        let run = search(
            &root,
            GREP,
            &format!(r#"{{"pattern":"hit","head_limit":1,{rebound},"cursor":"{context_cursor}"}}"#),
        )
        .await?
        .expect("built");
        assert!(matches!(failure(run), CallError::InvalidArguments(_)), "{rebound}");
    }
    let again = search(
        &root,
        GREP,
        &format!(r#"{{"pattern":"hit","head_limit":1,"context_lines":1,"cursor":"{context_cursor}"}}"#),
    )
    .await?
    .expect("built");
    assert!(content(again).contains("f1.txt:1: hit"));

    let files = search(
        &root,
        GREP,
        r#"{"pattern":"hit","mode":"files_with_matches","head_limit":1}"#,
    )
    .await?
    .expect("built");
    let files_cursor = cursor_of(&content(files));
    let replayed = search(
        &root,
        GREP,
        &format!(r#"{{"pattern":"hit","head_limit":1,"cursor":"{files_cursor}"}}"#),
    )
    .await?
    .expect("built");
    assert!(matches!(failure(replayed), CallError::InvalidArguments(_)));

    let counted = search(
        &root,
        GREP,
        &format!(r#"{{"pattern":"hit","mode":"count","cursor":"{files_cursor}"}}"#),
    )
    .await?
    .expect("built");
    assert!(matches!(failure(counted), CallError::InvalidArguments(_)));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built search tool components")]
#[tokio::test]
async fn the_shaping_arguments_are_validated_like_the_native_tool() -> anyhow::Result<()> {
    let root = TempRoot::new("shaping");
    let Some((engine, component)) = built(GREP)? else {
        return Ok(());
    };
    for input in [
        r#"{"pattern":"x","mode":"lines"}"#,
        r#"{"pattern":"x","mode":1}"#,
        r#"{"pattern":"x","offset":-1}"#,
        r#"{"pattern":"x","offset":"2"}"#,
        r#"{"pattern":"x","context_lines":-1}"#,
        r#"{"pattern":"x","context_lines":1.5}"#,
    ] {
        let run = describe_and_call(&engine, &component, root.state(), call(GREP, input)).await?;
        assert!(matches!(failure(run), CallError::InvalidArguments(_)), "{input}");
    }
    Ok(())
}
