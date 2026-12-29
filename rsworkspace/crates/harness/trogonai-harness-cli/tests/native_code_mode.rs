//! Code mode, end to end: a scripted model asks `trogonai-agent ask` to run a
//! program that calls a real MCP server or reads files of the workspace, and
//! only what the program keeps comes back to the model.
//!
//! Each runs once on djs, which is built into the agent, and once on the
//! QuickJS component. The QuickJS runs need
//! `target/components/trogonai-script-sandbox.wasm`, which
//! `mise run harness:component-script-sandbox` builds with wasi-sdk, so they are
//! ignored by default; run them with `--ignored` after building it.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use terminal_acceptance_tests::Reply;

use terminal_acceptance_tests::private_modes;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

const FINISHED: &str = "CODE_MODE_FINISHED";

/// Keeps two small facts about a result that is more than a megabyte long.
const PROGRAM: &str = r#"
const large = await mcp.call("mcp_bulk_large", {});
return { server: large.server, truncated: large.result.truncated === true };
"#;

/// Reports whether the call was refused instead of failing the program.
const CATCHING_PROGRAM: &str = r#"
try { await mcp.call("mcp_bulk_large", {}); return "ran"; }
catch (error) { return String(error.message).includes("permission") ? "refused by permission" : String(error.message); }
"#;

/// Finds the tool, reads its schema and calls it, all inside the program.
const DISCOVERING_PROGRAM: &str = r#"
const found = await mcp.search("large", { detail: "name" });
const tool = await mcp.describe(found[0].name);
const large = await mcp.call(tool.name, {});
return { name: tool.name, schema: typeof tool.inputSchema, server: large.server };
"#;

/// Reads two files side by side and keeps the lines that matter.
const READING_PROGRAM: &str = r#"
const texts = await Promise.all(["a.txt", "b.txt"].map((path) => tools.read_file({ path })));
return texts.flatMap((text) => text.split("\n")).filter((line) => line.includes("KEEP"));
"#;

/// Reads a file, edits it, and reads it again, catching what the edit throws.
const EDITING_PROGRAM: &str = r#"
const before = await tools.read_file({ path: "a.txt" });
let refused = null;
try { await tools.edit_file({ path: "a.txt", old_string: "KEEP alpha", new_string: "KEPT alpha" }); }
catch (error) { refused = String(error.message).includes("permission"); }
const after = await tools.read_file({ path: "a.txt" });
return { before: before.includes("KEEP alpha"), after: after.includes("KEPT alpha"), refused };
"#;

/// Edits a file, checks it with a command, and mends it when the check fails.
/// The last command leaves a process that means to outlive it.
const CHECKING_PROGRAM: &str = r#"
const check = () => tools.shell({ command: "grep -c KEPT a.txt b.txt" });
await tools.edit_file({ path: "a.txt", old_string: "KEEP alpha", new_string: "LOST alpha" });
const first = await check();
let mended = false;
if (first.exitCode !== 0) {
  await tools.edit_file({ path: "a.txt", old_string: "LOST alpha", new_string: "KEPT alpha" });
  mended = true;
}
const [second, left] = await Promise.all([
  check(),
  tools.shell({ command: "python3 daemon.py" }),
]);
return { first: first.exitCode, mended, second: second.exitCode, output: second.output, truncated: second.truncated, left: left.exitCode };
"#;

/// Leaves its command's session, and ends only once what it left is up.
const DAEMON: &str = r#"
import os, time
if os.fork():
    while not os.path.exists("daemon.pid"):
        time.sleep(0.01)
    os._exit(0)
os.setsid()
for stream in range(3):
    os.close(stream)
with open("daemon.new", "w") as record:
    record.write(str(os.getpid()))
os.rename("daemon.new", "daemon.pid")
time.sleep(60)
"#;

/// Asks for a tool the run does not have, and hands back what it is told.
const MISNAMING_PROGRAM: &str = r#"
try { await tools.read({ path: "a.txt" }); return "ran"; }
catch (error) { return error.message; }
"#;

fn component() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components/trogonai-script-sandbox.wasm")
}

fn replies(program: &str) -> Vec<terminal_acceptance_tests::Reply> {
    vec![
        Reply::Tool {
            id: "script",
            name: "run_script",
            arguments: json!({ "code": program }),
        },
        Reply::Text(FINISHED),
    ]
}

/// Allows the program and, when `allow_inner` is set, the MCP tool it calls.
fn configure(profile: &terminal_acceptance_tests::Profile, allow_inner: bool) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut permission = json!({ "*": "deny", "run_script": "allow" });
    if allow_inner {
        permission["mcp_bulk_large"] = json!("allow");
    }
    settings["permission"] = permission;
    // The programs here find their tools themselves; none is offered to the model up front.
    settings["context_limits"] = json!({ "mcp_upfront_schema_bytes": 0 });
    std::fs::write(path, settings.to_string()).unwrap();
    let fixture = fixture::path("mcp_large_text_server.py");
    private_modes::write_private(
        profile.home().join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"bulk":{
            "command":"/usr/bin/python3", "args":["-I","-S",fixture], "required":true
        }}})
        .to_string(),
    )
    .unwrap();
}

/// Runs `ask` with code mode on `engine`: `djs`, or the QuickJS component's path.
fn run_ask(profile: &terminal_acceptance_tests::Profile, engine: &OsStr) {
    let stdout = profile.home().join("stdout.internal.trogonai.md");
    let stderr = profile.home().join("stderr.internal.trogonai.md");
    let mut child = Command::new(agent_binary::path())
        .arg("ask")
        .arg("--no-save")
        .arg("Run the controlled tool acceptance request.")
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "xterm-256color")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_SCRIPT_SANDBOX", engine)
        .current_dir(profile.workspace())
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(stdout).unwrap())
        .stderr(std::fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(
                status.success(),
                "native ask failed: {}",
                std::fs::read_to_string(stderr).unwrap()
            );
            return;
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

fn advertised(request: &Value) -> Vec<String> {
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

fn only_what_the_program_keeps_reaches_the_model(engine: &OsStr) {
    let provider = terminal_acceptance_tests::Provider::new(replies(PROGRAM));
    let profile = terminal_acceptance_tests::Profile::new("code-mode-keeps", Some(provider.url()), false);
    configure(&profile, true);
    provider.retain_requests(&profile);
    run_ask(&profile, engine);

    assert!(
        advertised(&provider.request(0)).contains(&"run_script".to_owned()),
        "run_script is offered when the host has a sandbox"
    );
    let told = result(&provider.request(1), "script");
    assert_eq!(
        told,
        "{\"server\":\"bulk\",\"truncated\":true}\n\n[run_script made 1 call: mcp_bulk_large ok]"
    );
}

fn a_call_the_rules_do_not_allow_is_refused_to_the_program(engine: &OsStr) {
    let provider = terminal_acceptance_tests::Provider::new(replies(CATCHING_PROGRAM));
    let profile = terminal_acceptance_tests::Profile::new("code-mode-refused", Some(provider.url()), false);
    configure(&profile, false);
    provider.retain_requests(&profile);
    run_ask(&profile, engine);

    let told = result(&provider.request(1), "script");
    assert_eq!(
        told,
        "Tool error: \"refused by permission\"\n\n[run_script made 1 call: mcp_bulk_large refused]"
    );
}

fn a_program_finds_a_tool_without_the_model_seeing_its_schema(engine: &OsStr) {
    let provider = terminal_acceptance_tests::Provider::new(replies(DISCOVERING_PROGRAM));
    let profile = terminal_acceptance_tests::Profile::new("code-mode-discovers", Some(provider.url()), false);
    configure(&profile, true);
    provider.retain_requests(&profile);
    run_ask(&profile, engine);

    let told = result(&provider.request(1), "script");
    assert_eq!(
        told,
        "{\"name\":\"mcp_bulk_large\",\"schema\":\"object\",\"server\":\"bulk\"}\n\n[run_script made 1 call: mcp_bulk_large ok; 2 lookups]"
    );
    assert!(
        !advertised(&provider.request(1)).contains(&"mcp_bulk_large".to_owned()),
        "the program's lookups must not advertise the tool to the model"
    );
}

/// A run with no MCP server, whose rules allow the program and reading.
fn configure_files_only(profile: &terminal_acceptance_tests::Profile) {
    configure_files(profile, "deny");
}

/// The same run, with `edits` deciding every change to a file.
fn configure_files(profile: &terminal_acceptance_tests::Profile, edits: &str) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["permission"] = json!({ "*": "deny", "run_script": "allow", "read": "allow", "edit": edits });
    std::fs::write(path, settings.to_string()).unwrap();
    for (name, kept) in [("a.txt", "KEEP alpha"), ("b.txt", "KEEP beta")] {
        let text = format!("DROPPED one\n{kept}\nDROPPED two\n");
        std::fs::write(profile.workspace().join(name), text).unwrap();
    }
}

fn a_program_reads_two_files_and_returns_a_few_lines(engine: &OsStr) {
    let provider = terminal_acceptance_tests::Provider::new(replies(READING_PROGRAM));
    let profile = terminal_acceptance_tests::Profile::new("code-mode-reads", Some(provider.url()), false);
    configure_files_only(&profile);
    provider.retain_requests(&profile);
    run_ask(&profile, engine);

    let first = provider.request(0);
    let script = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "run_script")
        .unwrap()
        .to_string();
    assert!(script.contains("read_file"), "{script}");
    assert!(script.contains("Read-only built-ins"), "{script}");
    assert!(
        !script.contains("edit_file") && !script.contains("change files"),
        "{script}"
    );
    assert!(!script.contains("MCP") && !script.contains("mcp."), "{script}");

    let second = provider.request(1);
    let told = result(&second, "script");
    let (kept, calls) = told.split_once("\n\n").unwrap();
    assert_eq!(calls, "[run_script made 2 calls: read_file ok, read_file ok]");
    let kept: Vec<String> = serde_json::from_str(kept).unwrap();
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(
        kept[0].contains("KEEP alpha") && kept[1].contains("KEEP beta"),
        "{kept:?}"
    );
    assert!(
        !second.to_string().contains("DROPPED"),
        "what the program read and did not keep never reaches the model"
    );
}

fn a_program_reads_edits_and_reads_a_file_again(engine: &OsStr) {
    let provider = terminal_acceptance_tests::Provider::new(replies(EDITING_PROGRAM));
    let profile = terminal_acceptance_tests::Profile::new("code-mode-edits", Some(provider.url()), false);
    configure_files(&profile, "allow");
    provider.retain_requests(&profile);
    run_ask(&profile, engine);

    let first = provider.request(0);
    let script = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "run_script")
        .unwrap()
        .to_string();
    assert!(script.contains("Some change files"), "{script}");
    assert_eq!(
        result(&provider.request(1), "script"),
        "{\"before\":true,\"after\":true,\"refused\":null}\n\n\
         [files this script changed]\n- edited a.txt\n\n\
         [run_script made 3 calls: read_file ok, edit_file ok, read_file ok]"
    );
    assert_eq!(
        std::fs::read_to_string(profile.workspace().join("a.txt")).unwrap(),
        "DROPPED one\nKEPT alpha\nDROPPED two\n"
    );
}

fn an_edit_nobody_is_there_to_approve_is_refused_to_the_program(engine: &OsStr) {
    let provider = terminal_acceptance_tests::Provider::new(replies(EDITING_PROGRAM));
    let profile = terminal_acceptance_tests::Profile::new("code-mode-edit-asks", Some(provider.url()), false);
    configure_files(&profile, "ask");
    provider.retain_requests(&profile);
    run_ask(&profile, engine);

    assert_eq!(
        result(&provider.request(1), "script"),
        "{\"before\":true,\"after\":false,\"refused\":true}\n\n\
         [run_script made 3 calls: read_file ok, edit_file refused, read_file ok]"
    );
    assert_eq!(
        std::fs::read_to_string(profile.workspace().join("a.txt")).unwrap(),
        "DROPPED one\nKEEP alpha\nDROPPED two\n"
    );
}

fn a_program_edits_a_file_and_branches_on_the_exit_code_of_a_command(engine: &OsStr) {
    let provider = terminal_acceptance_tests::Provider::new(replies(CHECKING_PROGRAM));
    let profile = terminal_acceptance_tests::Profile::new("code-mode-commands", Some(provider.url()), false);
    configure_files(&profile, "allow");
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    // One rule offers the tool, the other decides the commands it runs.
    settings["permission"]["shell"] = json!("allow");
    settings["permission"]["bash"] = json!("allow");
    std::fs::write(path, settings.to_string()).unwrap();
    std::fs::write(profile.workspace().join("daemon.py"), DAEMON).unwrap();
    provider.retain_requests(&profile);
    run_ask(&profile, engine);

    let script = provider.request(0)["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "run_script")
        .unwrap()
        .to_string();
    assert!(script.contains("await tools.shell({ command })"), "{script}");

    let told = result(&provider.request(1), "script");
    let (returned, account) = told.split_once("\n\n").unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(returned).unwrap_or_else(|_| panic!("the program did not return: {told}")),
        json!({
            "first": 1, "mended": true, "second": 0,
            "output": "a.txt:1\nb.txt:0\n", "truncated": false, "left": 0
        }),
        "{told}"
    );
    let (list, calls) = account.split_once("\n\n").unwrap();
    let lines: Vec<&str> = list.lines().collect();
    assert_eq!(
        lines,
        [
            "[files this script changed and commands it ran, in order]",
            "- edited a.txt",
            "- `grep -c KEPT a.txt b.txt`: exit code 1",
            "- edited a.txt",
            "- `grep -c KEPT a.txt b.txt`: exit code 0",
            "- `python3 daemon.py`: exit code 0",
        ],
        "{told}"
    );
    assert_eq!(
        calls,
        "[run_script made 5 calls: edit_file ok, shell ok, edit_file ok, shell ok, shell ok]"
    );
    let daemon = std::fs::read_to_string(profile.workspace().join("daemon.pid")).unwrap();
    let alive = Command::new("kill")
        .args(["-0", daemon.trim()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(!alive, "the script left process {daemon} running");
}

fn a_wrong_tool_name_tells_the_program_the_ones_there_are(engine: &OsStr) {
    let provider = terminal_acceptance_tests::Provider::new(replies(MISNAMING_PROGRAM));
    let profile = terminal_acceptance_tests::Profile::new("code-mode-misnames", Some(provider.url()), false);
    configure_files_only(&profile);
    provider.retain_requests(&profile);
    run_ask(&profile, engine);

    let told = result(&provider.request(1), "script");
    assert!(
        told.starts_with("Tool error: \"tools.read does not exist; tools has read_file.\""),
        "only the tools this run offers are named: {told}"
    );
}

#[test]
fn a_program_reads_two_files_and_returns_a_few_lines_on_djs() {
    a_program_reads_two_files_and_returns_a_few_lines(OsStr::new("djs"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn a_program_reads_two_files_and_returns_a_few_lines_on_quickjs() {
    a_program_reads_two_files_and_returns_a_few_lines(component().as_os_str());
}

#[test]
fn a_program_reads_edits_and_reads_a_file_again_on_djs() {
    a_program_reads_edits_and_reads_a_file_again(OsStr::new("djs"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn a_program_reads_edits_and_reads_a_file_again_on_quickjs() {
    a_program_reads_edits_and_reads_a_file_again(component().as_os_str());
}

#[test]
fn a_program_edits_a_file_and_branches_on_the_exit_code_of_a_command_on_djs() {
    a_program_edits_a_file_and_branches_on_the_exit_code_of_a_command(OsStr::new("djs"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn a_program_edits_a_file_and_branches_on_the_exit_code_of_a_command_on_quickjs() {
    a_program_edits_a_file_and_branches_on_the_exit_code_of_a_command(component().as_os_str());
}

#[test]
fn an_edit_nobody_is_there_to_approve_is_refused_to_the_program_on_djs() {
    an_edit_nobody_is_there_to_approve_is_refused_to_the_program(OsStr::new("djs"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn an_edit_nobody_is_there_to_approve_is_refused_to_the_program_on_quickjs() {
    an_edit_nobody_is_there_to_approve_is_refused_to_the_program(component().as_os_str());
}

#[test]
fn a_wrong_tool_name_tells_the_program_the_ones_there_are_on_djs() {
    a_wrong_tool_name_tells_the_program_the_ones_there_are(OsStr::new("djs"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn a_wrong_tool_name_tells_the_program_the_ones_there_are_on_quickjs() {
    a_wrong_tool_name_tells_the_program_the_ones_there_are(component().as_os_str());
}

#[test]
fn only_what_the_program_keeps_reaches_the_model_on_djs() {
    only_what_the_program_keeps_reaches_the_model(OsStr::new("djs"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn only_what_the_program_keeps_reaches_the_model_on_quickjs() {
    only_what_the_program_keeps_reaches_the_model(component().as_os_str());
}

#[test]
fn a_call_the_rules_do_not_allow_is_refused_to_the_program_on_djs() {
    a_call_the_rules_do_not_allow_is_refused_to_the_program(OsStr::new("djs"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn a_call_the_rules_do_not_allow_is_refused_to_the_program_on_quickjs() {
    a_call_the_rules_do_not_allow_is_refused_to_the_program(component().as_os_str());
}

#[test]
fn a_program_finds_a_tool_without_the_model_seeing_its_schema_on_djs() {
    a_program_finds_a_tool_without_the_model_seeing_its_schema(OsStr::new("djs"));
}

#[test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
fn a_program_finds_a_tool_without_the_model_seeing_its_schema_on_quickjs() {
    a_program_finds_a_tool_without_the_model_seeing_its_schema(component().as_os_str());
}
