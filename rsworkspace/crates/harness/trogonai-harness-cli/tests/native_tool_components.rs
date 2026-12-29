//! Tool components, end to end: a scripted model asks `trogonai-agent ask` to
//! read a file, list a directory, write or edit a file, create a folder,
//! delete a file, or rename or copy one, and the answer
//! comes from the component rather than the native tool when
//! `TROGONAI_AGENT_TOOL_COMPONENTS` selects it. Reads and listings reach the
//! workspace and the paths outside it policy allows. A write or edit is
//! staged inside the workspace, judged by the profile's permission rules, and
//! committed by its component only once it is allowed. A folder or a
//! deletion is approved as a path, and a rename or a copy as a whole call, as
//! the native tools' are, and carried out by its component.
//!
//! These need the tool components `mise run harness:components` builds. A checkout
//! that has not built them reports them ignored. Once they are built, the binary
//! under test carries them too, and the tests of what it serves with nothing
//! selected run; before, the test of a binary with no file tools runs instead.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use terminal_acceptance_tests::Reply;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
#[path = "support/tool_components.rs"]
mod tool_components;

const FINISHED: &str = "TOOL_COMPONENT_FINISHED";

/// What only the write and edit components say about themselves: they change
/// files inside the admitted workspace, where the native tools offer external
/// paths too.
const WORKSPACE_ONLY: &str = "Paths are workspace-relative.";

/// The selection that once kept the native file tools, now refused.
const NATIVE: &str = "native";

fn read_then_finish(path: &str) -> Vec<terminal_acceptance_tests::Reply> {
    calls_then_finish(&[("read", "read_file", path)])
}

fn list_then_finish(path: &str) -> Vec<terminal_acceptance_tests::Reply> {
    calls_then_finish(&[("list", "list_files", path)])
}

/// One model turn per call, in order, then the closing text.
fn calls_then_finish(calls: &[(&'static str, &'static str, &str)]) -> Vec<terminal_acceptance_tests::Reply> {
    calls
        .iter()
        .map(|(id, name, path)| Reply::Tool {
            id,
            name,
            arguments: json!({ "path": path }),
        })
        .chain(std::iter::once(Reply::Text(FINISHED)))
        .collect()
}

/// Points the profile at `provider` and keeps what it is sent.
///
/// The paths a call names depend on the profile, so the provider is built
/// after it.
fn point_at(profile: &terminal_acceptance_tests::Profile, provider: &terminal_acceptance_tests::Provider) {
    let url = provider.url().to_owned();
    update_settings(profile, |settings| {
        settings["provider"] = json!("pty");
        settings["models"] = json!({"pty":"pty/model"});
        settings["providers"] = json!({"pty": {
            "protocol":"openai-chat-completions", "base_url":url,
            "auth":{"type":"none"}, "tool_choice_mode":"send"
        }});
    });
    provider.retain_requests(profile);
}

/// One tool call, then a closing reply.
fn call_then_finish(id: &'static str, name: &'static str, arguments: Value) -> Vec<terminal_acceptance_tests::Reply> {
    vec![Reply::Tool { id, name, arguments }, Reply::Text(FINISHED)]
}

fn update_settings(profile: &terminal_acceptance_tests::Profile, change: impl FnOnce(&mut Value)) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    change(&mut settings);
    std::fs::write(path, settings.to_string()).unwrap();
}

fn run_ask(profile: &terminal_acceptance_tests::Profile, components: Option<&Path>) {
    let status = run_ask_to_exit(profile, components);
    assert!(
        status.success(),
        "native ask failed: {}",
        std::fs::read_to_string(profile.home().join("stderr.internal.trogonai.md")).unwrap()
    );
}

/// Runs `ask` to its exit, which is not a success when policy refused a call.
fn run_ask_to_exit(
    profile: &terminal_acceptance_tests::Profile,
    components: Option<&Path>,
) -> std::process::ExitStatus {
    let stdout = profile.home().join("stdout.internal.trogonai.md");
    let stderr = profile.home().join("stderr.internal.trogonai.md");
    let mut command = Command::new(agent_binary::path());
    command
        .arg("ask")
        .arg("--no-save")
        .arg("Read the controlled file.")
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "xterm-256color")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_TRACE_LOG", trace_log(profile))
        .env("TROGONAI_AGENT_TRACE_SCOPES", "tool_component")
        .current_dir(profile.workspace())
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(stdout).unwrap())
        .stderr(std::fs::File::create(&stderr).unwrap());
    if let Some(components) = components {
        command.env("TROGONAI_AGENT_TOOL_COMPONENTS", components);
    }
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "native ask exceeded its bound: {}",
                std::fs::read_to_string(stderr).unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn trace_log(profile: &terminal_acceptance_tests::Profile) -> PathBuf {
    profile.home().join("tool-component-trace.internal.trogonai.md")
}

/// What the host recorded about the call `id`, when a component served it.
///
/// The trace is the host's account of which executor answered, so a test
/// reads it rather than inferring the executor from what the answer says.
fn served(profile: &terminal_acceptance_tests::Profile, id: &str) -> Option<String> {
    let trace = std::fs::read_to_string(trace_log(profile)).unwrap_or_default();
    let call = format!("call_id={id} ");
    trace
        .lines()
        .find(|line| line.contains("served") && line.contains(&call))
        .map(str::to_owned)
}

fn assert_served(profile: &terminal_acceptance_tests::Profile, id: &str, external_target: &str) {
    let line = served(profile, id).unwrap_or_else(|| {
        panic!(
            "no component served {id}: {}",
            std::fs::read_to_string(trace_log(profile)).unwrap_or_default()
        )
    });
    assert!(line.contains(&format!("external_target={external_target} ")), "{line}");
}

/// Both the native tools and the components say a path may point outside the
/// workspace, subject to policy. Checks the parts any wording of that keeps.
fn assert_offers_external_paths(description: &str) {
    assert!(
        description.contains("external") && description.contains("subject to permission policy"),
        "{description}"
    );
}

/// What the call `id` was told, if it was made.
fn told(request: &Value, id: &str) -> Option<String> {
    request["messages"]
        .as_array()?
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)?["content"]
        .as_str()
        .map(str::to_owned)
}

fn result(request: &Value, id: &str) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn read_file_description(request: &Value) -> String {
    tool_description(request, "read_file")
}

/// The names of the tools a provider request offers.
#[cfg(not(trogonai_embedded_tool_components))]
fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn tool_description(request: &Value, name: &str) -> String {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == name)
        .unwrap_or_else(|| panic!("{name} is offered"))["function"]["description"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_model_listing_is_answered_by_the_selected_component() {
    let components = tool_components::directory();
    let provider = terminal_acceptance_tests::Provider::new(list_then_finish("src"));
    let profile = terminal_acceptance_tests::Profile::new("tool-component-list", Some(provider.url()), false);
    std::fs::create_dir_all(profile.workspace().join("src/core")).unwrap();
    std::fs::write(profile.workspace().join("src/main.rs"), "fn main() {}\n").unwrap();
    provider.retain_requests(&profile);

    run_ask(&profile, Some(&components));

    assert_served(&profile, "list", "none");
    let description = tool_description(&provider.request(0), "list_files");
    assert_offers_external_paths(&description);
    let told = result(&provider.request(1), "list");
    assert_eq!(told, "src:\n- core/\n- main.rs\n");
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_model_read_is_answered_by_the_selected_component() {
    let components = tool_components::directory();
    let provider = terminal_acceptance_tests::Provider::new(read_then_finish("note.txt"));
    let profile = terminal_acceptance_tests::Profile::new("tool-component-read", Some(provider.url()), false);
    std::fs::write(profile.workspace().join("note.txt"), "kept in the workspace\n").unwrap();
    provider.retain_requests(&profile);

    run_ask(&profile, Some(&components));

    assert_served(&profile, "read", "none");
    let description = read_file_description(&provider.request(0));
    assert_offers_external_paths(&description);
    let told = result(&provider.request(1), "read");
    assert!(told.contains("kept in the workspace"), "{told}");
}

/// The calls the external-path tests make: a file and its directory, each by
/// an absolute path, by `~/`, and by a `../` escape from the workspace.
fn external_calls(
    profile: &terminal_acceptance_tests::Profile,
) -> (Vec<(&'static str, &'static str, String)>, PathBuf) {
    let outside = profile.home().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("note.txt"), "OUTSIDE_THE_WORKSPACE\n").unwrap();
    let absolute = outside.to_str().unwrap().to_owned();
    let calls = vec![
        ("read-absolute", "read_file", format!("{absolute}/note.txt")),
        ("read-home", "read_file", "~/outside/note.txt".to_owned()),
        ("read-escape", "read_file", "../outside/note.txt".to_owned()),
        ("list-absolute", "list_files", absolute),
        ("list-home", "list_files", "~/outside".to_owned()),
        ("list-escape", "list_files", "../outside".to_owned()),
    ];
    (calls, outside)
}

fn external_provider(calls: &[(&'static str, &'static str, String)]) -> terminal_acceptance_tests::Provider {
    let calls: Vec<_> = calls
        .iter()
        .map(|(id, name, path)| (*id, *name, path.as_str()))
        .collect();
    terminal_acceptance_tests::Provider::new(calls_then_finish(&calls))
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_selected_component_reads_and_lists_external_paths_policy_allows() {
    let components = tool_components::directory();
    let profile = terminal_acceptance_tests::Profile::new("tool-component-external", None, false);
    let (calls, outside) = external_calls(&profile);
    let provider = external_provider(&calls);
    point_at(&profile, &provider);
    // A read outside the workspace needs someone's say-so, and `ask` has nobody
    // to ask, so the policy that allows these is written down.
    let allowed = outside.to_str().unwrap();
    update_settings(&profile, |settings| {
        let rules = json!({ allowed: "allow", format!("{allowed}/**"): "allow" });
        settings["permission"] = json!({ "read_file": rules, "list_files": rules });
    });

    run_ask(&profile, Some(&components));

    let last = provider.request(calls.len());
    for (id, _, _) in &calls {
        // `ask` gives policy no home to resolve `~` against, so a home path is
        // refused before any tool runs, as it is for the native tools: the
        // contract test below holds the two to the same answer, and the ACP
        // tests in native_protocol_wire.rs read from an actual home.
        if id.ends_with("-home") {
            assert_eq!(served(&profile, id), None, "{id}");
            assert!(result(&last, id).contains("HomeNotSet"), "{id}");
        } else {
            assert_served(&profile, id, "lent");
        }
    }
    for (id, _, _) in calls[..3].iter().filter(|(id, _, _)| !id.ends_with("-home")) {
        assert_eq!(
            result(&last, id),
            format!(
                "<path>{}</path>\n<content>\n1: OUTSIDE_THE_WORKSPACE\n</content>",
                outside.join("note.txt").display()
            ),
            "{id}"
        );
    }
    for (id, _, _) in calls[3..].iter().filter(|(id, _, _)| !id.ends_with("-home")) {
        assert_eq!(
            result(&last, id),
            format!("{}:\n- note.txt\n", outside.display()),
            "{id}"
        );
    }
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_selected_component_reaches_no_external_path_a_rule_denies() {
    let components = tool_components::directory();
    let profile = terminal_acceptance_tests::Profile::new("tool-component-denied", None, false);
    let (calls, outside) = external_calls(&profile);
    let provider = external_provider(&calls);
    point_at(&profile, &provider);
    let denied = outside.to_str().unwrap();
    update_settings(&profile, |settings| {
        let rules = json!({ denied: "deny", format!("{denied}/**"): "deny" });
        settings["permission"] = json!({ "read_file": rules, "list_files": rules });
    });

    // A run whose calls policy refused does not exit successfully, and the
    // turn ends once refusals repeat, so not every scripted call is made.
    let _ = run_ask_to_exit(&profile, Some(&components));

    let requests = provider.requests();
    let last = requests.last().expect("the model was asked at least once");
    let mut refused = 0;
    for (id, _, _) in &calls {
        // Policy refused every call before any component was asked.
        assert_eq!(served(&profile, id), None, "{id}");
        let Some(told) = told(last, id) else {
            continue;
        };
        refused += 1;
        assert!(!told.contains("OUTSIDE_THE_WORKSPACE"), "{id}: {told}");
        assert!(!told.contains("- note.txt"), "{id}: {told}");
    }
    assert!(refused >= 2, "the turn made and refused at least two calls");
    assert!(
        std::fs::read_to_string(trace_log(&profile))
            .unwrap_or_default()
            .lines()
            .all(|line| !line.contains("event=served")),
        "no component served anything"
    );
}

/// A binary built without the components has no file tools, and says so.
#[cfg(not(trogonai_embedded_tool_components))]
#[test]
fn without_the_variable_a_binary_without_built_in_components_has_no_file_tools() {
    let provider = terminal_acceptance_tests::Provider::new(read_then_finish("note.txt"));
    let profile = terminal_acceptance_tests::Profile::new("tool-component-unset", Some(provider.url()), false);
    std::fs::write(profile.workspace().join("note.txt"), "kept in the workspace\n").unwrap();
    provider.retain_requests(&profile);

    let _ = run_ask_to_exit(&profile, None);

    assert_eq!(served(&profile, "read"), None, "no component is selected");
    let offered = tool_names(&provider.request(0));
    assert!(!offered.contains(&"read_file".to_owned()), "{offered:?}");
    let stderr = std::fs::read_to_string(profile.home().join("stderr.internal.trogonai.md")).unwrap();
    assert!(stderr.contains("no file-tool components"), "{stderr}");
}

#[test]
fn native_is_refused_by_name_rather_than_served() {
    let provider = terminal_acceptance_tests::Provider::new(read_then_finish("note.txt"));
    let profile = terminal_acceptance_tests::Profile::new("tool-component-native", Some(provider.url()), false);
    provider.retain_requests(&profile);

    let status = run_ask_to_exit(&profile, Some(Path::new(NATIVE)));

    assert!(!status.success(), "`native` no longer selects anything");
    let stderr = std::fs::read_to_string(profile.home().join("stderr.internal.trogonai.md")).unwrap();
    assert!(stderr.contains("`native` is no longer a selection"), "{stderr}");
}

/// A release carries the components and serves them with nothing selected.
#[cfg(trogonai_embedded_tool_components)]
#[test]
fn without_the_variable_a_binary_with_built_in_components_serves_them() {
    let provider = terminal_acceptance_tests::Provider::new(calls_then_finish(&[
        ("read", "read_file", "note.txt"),
        ("list", "list_files", "."),
    ]));
    let profile = terminal_acceptance_tests::Profile::new("tool-component-built-in", Some(provider.url()), false);
    std::fs::write(profile.workspace().join("note.txt"), "kept in the workspace\n").unwrap();
    provider.retain_requests(&profile);

    run_ask(&profile, None);

    assert_served(&profile, "read", "none");
    assert_served(&profile, "list", "none");
    let told = result(&provider.request(1), "read");
    assert!(told.contains("kept in the workspace"), "{told}");
}

/// A write or edit served by its component, under the given permission rules.
struct Change {
    profile: terminal_acceptance_tests::Profile,
    provider: terminal_acceptance_tests::Provider,
}

impl Change {
    /// Runs `name` with `arguments` once under the `permission` rules.
    fn run(label: &str, name: &'static str, arguments: Value, permission: Value, prepare: impl FnOnce(&Path)) -> Self {
        let components = tool_components::directory();
        let provider = terminal_acceptance_tests::Provider::new(call_then_finish("change", name, arguments));
        let profile = terminal_acceptance_tests::Profile::new(label, Some(provider.url()), false);
        let settings = profile.home().join(".trogonai-agent/settings.json");
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
        // The profile asks before every change, which a run with no terminal
        // can only refuse; a call meant to land runs with full access, which
        // admits it by rule, and a refused one keeps the profile's mode.
        if permission == json!({"*": "allow"}) {
            saved["permission_mode"] = json!("yolo");
        }
        saved["permission"] = permission;
        std::fs::write(&settings, saved.to_string()).unwrap();
        prepare(&profile.workspace());
        provider.retain_requests(&profile);
        // A refused change makes the run exit unsuccessfully; what the model
        // was told is what these tests check.
        run_ask_to_exit(&profile, Some(&components));
        Self { profile, provider }
    }

    fn told(&self) -> String {
        result(&self.provider.request(1), "change")
    }

    fn workspace(&self) -> PathBuf {
        self.profile.workspace()
    }
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn an_allowed_component_write_lands_and_is_reported_like_a_native_write() {
    let change = Change::run(
        "tool-component-write",
        "write_file",
        json!({"path": "out/new.txt", "content": "hello\n"}),
        json!({"*": "allow"}),
        |_| {},
    );

    let description = tool_description(&change.provider.request(0), "write_file");
    assert!(
        description.contains(WORKSPACE_ONLY),
        "the model is offered the component's write_file: {description}"
    );
    assert_eq!(
        std::fs::read_to_string(change.workspace().join("out/new.txt")).unwrap(),
        "hello\n",
        "the component created the missing parent and wrote the file"
    );
    assert_eq!(change.told(), "wrote out/new.txt (6 bytes)");
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_denied_component_write_leaves_the_workspace_untouched() {
    let change = Change::run(
        "tool-component-write-denied",
        "write_file",
        json!({"path": "kept.txt", "content": "replaced"}),
        json!({"edit": "deny"}),
        |workspace| std::fs::write(workspace.join("kept.txt"), "original").unwrap(),
    );

    assert_eq!(
        std::fs::read_to_string(change.workspace().join("kept.txt")).unwrap(),
        "original"
    );
    assert!(!change.told().contains("wrote"), "{}", change.told());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn an_allowed_component_edit_replaces_its_one_match() {
    let change = Change::run(
        "tool-component-edit",
        "edit_file",
        json!({"path": "notes.txt", "old_string": "two", "new_string": "2"}),
        json!({"*": "allow"}),
        |workspace| std::fs::write(workspace.join("notes.txt"), "one two three\n").unwrap(),
    );

    assert_eq!(
        std::fs::read_to_string(change.workspace().join("notes.txt")).unwrap(),
        "one 2 three\n"
    );
    assert_eq!(change.told(), "edited notes.txt (12 bytes)");
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_edit_reaches_a_file_as_large_as_native_takes() {
    let mut before = "a".repeat(12 * 1024 * 1024);
    before.push_str("\nmarker\n");
    let expected = before.replace("marker", "edited");
    let change = Change::run(
        "tool-component-edit-large",
        "edit_file",
        json!({"path": "large.txt", "old_string": "marker", "new_string": "edited"}),
        json!({"*": "allow"}),
        move |workspace| std::fs::write(workspace.join("large.txt"), &before).unwrap(),
    );

    assert!(
        std::fs::read_to_string(change.workspace().join("large.txt")).unwrap() == expected,
        "{}",
        change.told()
    );
    assert_eq!(change.told(), format!("edited large.txt ({} bytes)", expected.len()));
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn an_edit_whose_old_text_is_absent_is_refused_in_the_native_words() {
    let change = Change::run(
        "tool-component-edit-missing",
        "edit_file",
        json!({"path": "notes.txt", "old_string": "four", "new_string": "4"}),
        json!({"*": "allow"}),
        |workspace| std::fs::write(workspace.join("notes.txt"), "one two three\n").unwrap(),
    );

    assert!(
        change.told().contains("edit_file failed: old_string not found in file"),
        "{}",
        change.told()
    );
    assert_eq!(
        std::fs::read_to_string(change.workspace().join("notes.txt")).unwrap(),
        "one two three\n"
    );
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_write_of_the_same_contents_says_nothing_changed() {
    let change = Change::run(
        "tool-component-write-same",
        "write_file",
        json!({"path": "same.txt", "content": "same\n"}),
        json!({"*": "allow"}),
        |workspace| std::fs::write(workspace.join("same.txt"), "same\n").unwrap(),
    );

    assert_eq!(
        change.told(),
        "No changes to same.txt; it already contains the requested content"
    );
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_cannot_write_outside_the_workspace() {
    let change = Change::run(
        "tool-component-write-outside",
        "write_file",
        json!({"path": "../escaped.txt", "content": "outside"}),
        json!({"*": "allow"}),
        |_| {},
    );

    let parent = change
        .workspace()
        .parent()
        .expect("the workspace has a parent")
        .to_path_buf();
    assert!(!parent.join("escaped.txt").exists(), "{}", change.told());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn an_allowed_component_create_folder_makes_it_and_answers_in_the_native_words() {
    let change = Change::run(
        "tool-component-create-folder",
        "create_folder",
        json!({"path": "out/new"}),
        json!({"*": "allow"}),
        |_| {},
    );

    let description = tool_description(&change.provider.request(0), "create_folder");
    assert!(
        description.contains(WORKSPACE_ONLY),
        "the model is offered the component's create_folder: {description}"
    );
    assert!(served(&change.profile, "change").is_some(), "a component served it");
    assert!(change.workspace().join("out/new").is_dir());
    assert_eq!(change.told(), "created out/new");
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_create_folder_over_an_existing_directory_changes_nothing() {
    let change = Change::run(
        "tool-component-create-folder-existing",
        "create_folder",
        json!({"path": "kept"}),
        json!({"*": "allow"}),
        |workspace| {
            std::fs::create_dir(workspace.join("kept")).unwrap();
            std::fs::write(workspace.join("kept/inside.txt"), "x").unwrap();
        },
    );

    assert_eq!(change.told(), "directory already exists: kept");
    assert_eq!(
        std::fs::read_to_string(change.workspace().join("kept/inside.txt")).unwrap(),
        "x"
    );
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_create_folder_over_a_file_is_refused_in_the_native_words() {
    let change = Change::run(
        "tool-component-create-folder-file",
        "create_folder",
        json!({"path": "taken"}),
        json!({"*": "allow"}),
        |workspace| std::fs::write(workspace.join("taken"), "a file").unwrap(),
    );

    assert!(
        change
            .told()
            .contains("create_folder failed: target exists and is not a directory: taken"),
        "{}",
        change.told()
    );
    assert!(change.workspace().join("taken").is_file());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_denied_component_create_folder_leaves_the_workspace_untouched() {
    let change = Change::run(
        "tool-component-create-folder-denied",
        "create_folder",
        json!({"path": "never"}),
        json!({"create_folder": "deny"}),
        |_| {},
    );

    assert!(!change.workspace().join("never").exists(), "{}", change.told());
    assert!(!change.told().contains("created"), "{}", change.told());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_cannot_create_a_folder_outside_the_workspace() {
    let change = Change::run(
        "tool-component-create-folder-outside",
        "create_folder",
        json!({"path": "../escaped-folder"}),
        json!({"*": "allow"}),
        |_| {},
    );

    let parent = change
        .workspace()
        .parent()
        .expect("the workspace has a parent")
        .to_path_buf();
    assert!(!parent.join("escaped-folder").exists(), "{}", change.told());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn an_allowed_component_delete_removes_the_file_and_answers_in_the_native_words() {
    let change = Change::run(
        "tool-component-delete",
        "delete_file",
        json!({"path": "old.txt"}),
        json!({"*": "allow"}),
        |workspace| std::fs::write(workspace.join("old.txt"), "x").unwrap(),
    );

    let description = tool_description(&change.provider.request(0), "delete_file");
    assert!(
        description.contains(WORKSPACE_ONLY),
        "the model is offered the component's delete_file: {description}"
    );
    assert!(served(&change.profile, "change").is_some(), "a component served it");
    assert!(!change.workspace().join("old.txt").exists());
    assert_eq!(change.told(), "deleted old.txt");
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_delete_of_a_directory_that_is_not_empty_is_refused_in_the_native_words() {
    let change = Change::run(
        "tool-component-delete-full",
        "delete_file",
        json!({"path": "full"}),
        json!({"*": "allow"}),
        |workspace| {
            std::fs::create_dir(workspace.join("full")).unwrap();
            std::fs::write(workspace.join("full/kept.txt"), "x").unwrap();
        },
    );

    assert!(
        change.told().contains("delete_file failed: directory not empty: full"),
        "{}",
        change.told()
    );
    assert!(change.workspace().join("full/kept.txt").is_file());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_delete_of_a_missing_path_is_refused_before_any_component_runs() {
    let change = Change::run(
        "tool-component-delete-missing",
        "delete_file",
        json!({"path": "never.txt"}),
        json!({"*": "allow"}),
        |_| {},
    );

    // The core resolves an existing-path target before any executor runs, so
    // the answer is the one the native tool gets, and no component is asked.
    assert_eq!(change.told(), "Tool error: Path not found: never.txt");
    assert!(
        served(&change.profile, "change").is_none(),
        "no component served a call whose target does not exist"
    );
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_denied_component_delete_leaves_the_file() {
    let change = Change::run(
        "tool-component-delete-denied",
        "delete_file",
        json!({"path": "kept.txt"}),
        json!({"delete_file": "deny"}),
        |workspace| std::fs::write(workspace.join("kept.txt"), "x").unwrap(),
    );

    assert!(change.workspace().join("kept.txt").is_file(), "{}", change.told());
    assert!(!change.told().contains("deleted"), "{}", change.told());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_cannot_delete_outside_the_workspace() {
    let change = Change::run(
        "tool-component-delete-outside",
        "delete_file",
        json!({"path": "../outside-delete.txt"}),
        json!({"*": "allow"}),
        |workspace| {
            std::fs::write(workspace.parent().unwrap().join("outside-delete.txt"), "keep").unwrap();
        },
    );

    let outside = change
        .workspace()
        .parent()
        .expect("the workspace has a parent")
        .join("outside-delete.txt");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep", "{}", change.told());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn an_allowed_component_rename_moves_the_file_and_answers_in_the_native_words() {
    let change = Change::run(
        "tool-component-rename",
        "rename_file",
        json!({"old_path": "old.txt", "new_path": "moved/new.txt"}),
        json!({"*": "allow"}),
        |workspace| std::fs::write(workspace.join("old.txt"), "x").unwrap(),
    );

    let description = tool_description(&change.provider.request(0), "rename_file");
    assert!(
        description.contains(WORKSPACE_ONLY),
        "the model is offered the component's rename_file: {description}"
    );
    assert!(served(&change.profile, "change").is_some(), "a component served it");
    assert!(!change.workspace().join("old.txt").exists());
    assert!(change.workspace().join("moved/new.txt").is_file());
    assert_eq!(change.told(), "renamed old.txt -> moved/new.txt");
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn an_allowed_component_copy_duplicates_the_file_and_answers_in_the_native_words() {
    let change = Change::run(
        "tool-component-copy",
        "copy_file",
        json!({"source": "template.txt", "destination": "out/copy.txt"}),
        json!({"*": "allow"}),
        |workspace| std::fs::write(workspace.join("template.txt"), "hello").unwrap(),
    );

    let description = tool_description(&change.provider.request(0), "copy_file");
    assert!(
        description.contains(WORKSPACE_ONLY),
        "the model is offered the component's copy_file: {description}"
    );
    assert!(served(&change.profile, "change").is_some(), "a component served it");
    assert_eq!(
        std::fs::read_to_string(change.workspace().join("out/copy.txt")).unwrap(),
        "hello"
    );
    assert!(change.workspace().join("template.txt").is_file());
    assert_eq!(change.told(), "copied template.txt -> out/copy.txt");
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_rename_of_a_missing_source_is_refused_in_the_native_words() {
    let change = Change::run(
        "tool-component-rename-missing",
        "rename_file",
        json!({"old_path": "never.txt", "new_path": "new.txt"}),
        json!({"*": "allow"}),
        |_| {},
    );

    assert!(
        change
            .told()
            .contains("Unable to resolve rename source: never.txt (FileNotFound)"),
        "{}",
        change.told()
    );
    assert!(!change.workspace().join("new.txt").exists());
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_denied_component_rename_or_copy_changes_nothing() {
    for (label, name, arguments) in [
        (
            "tool-component-rename-denied",
            "rename_file",
            json!({"old_path": "kept.txt", "new_path": "moved.txt"}),
        ),
        (
            "tool-component-copy-denied",
            "copy_file",
            json!({"source": "kept.txt", "destination": "copied.txt"}),
        ),
    ] {
        let change = Change::run(label, name, arguments, json!({ (name): "deny" }), |workspace| {
            std::fs::write(workspace.join("kept.txt"), "x").unwrap()
        });

        assert!(
            change.workspace().join("kept.txt").is_file(),
            "{name}: {}",
            change.told()
        );
        assert!(!change.workspace().join("moved.txt").exists(), "{name}");
        assert!(!change.workspace().join("copied.txt").exists(), "{name}");
    }
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn a_component_cannot_rename_or_copy_outside_the_workspace() {
    for (label, name, arguments) in [
        (
            "tool-component-rename-outside",
            "rename_file",
            json!({"old_path": "kept.txt", "new_path": "../escaped-rename.txt"}),
        ),
        (
            "tool-component-copy-outside",
            "copy_file",
            json!({"source": "kept.txt", "destination": "../escaped-copy.txt"}),
        ),
    ] {
        let change = Change::run(label, name, arguments, json!({"*": "allow"}), |workspace| {
            std::fs::write(workspace.join("kept.txt"), "x").unwrap();
        });

        let parent = change
            .workspace()
            .parent()
            .expect("the workspace has a parent")
            .to_path_buf();
        assert!(change.workspace().join("kept.txt").is_file(), "{name}");
        assert!(!parent.join("escaped-rename.txt").exists(), "{name}: {}", change.told());
        assert!(!parent.join("escaped-copy.txt").exists(), "{name}: {}", change.told());
    }
}
