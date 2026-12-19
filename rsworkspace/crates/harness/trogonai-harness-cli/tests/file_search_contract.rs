//! Search authorization must survive discovered aliases without losing approved content.
//!
//! Each contract runs against the `grep_files` component
//! `TROGONAI_AGENT_TOOL_COMPONENTS` selects. Cargo reports it as ignored when
//! `mise run harness:file-tool-components` has not built the components; Bazel
//! builds them for this test.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt as _;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

/// The directory of components that answer the calls.
///
/// The native file tools were removed, so the components are the only
/// `grep_files` a launch can serve. The component host opens every file
/// without following a symbolic link, so a match reached only through a link
/// inside a granted root is not reported until links are resolved there.
struct Served(PathBuf);

impl Served {
    /// The built components, from the directory the build script checked: the
    /// one `TROGONAI_HARNESS_COMPONENTS_DIR` names, or else the workspace's
    /// `target/components`.
    ///
    /// The path is absolute because Bazel names the directory relative to the
    /// one the test starts in, and the agent starts in its own workspace.
    fn components() -> Self {
        let directory = option_env!("TROGONAI_HARNESS_COMPONENTS_DIR").map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components"),
            PathBuf::from,
        );
        let directory = std::path::absolute(directory).expect("the components path resolves");
        for name in [
            "trogonai-workspace-read-tool.wasm",
            "trogonai-list-files-tool.wasm",
            "trogonai-grep-tool.wasm",
            "trogonai-glob-tool.wasm",
            "trogonai-write-tool.wasm",
            "trogonai-edit-tool.wasm",
        ] {
            assert!(
                directory.join(name).is_file(),
                "{} has no {name}; run mise run harness:file-tool-components",
                directory.display()
            );
        }
        Self(directory)
    }
}

/// How long one ask may run before it is taken to have hung.
///
/// A component ask compiles every selected component before its first call,
/// which takes several seconds in a debug build and more while the other
/// contract cases compile theirs at the same time.
const ASK_BOUND: Duration = Duration::from_secs(90);

fn local_command(profile: &terminal_acceptance_tests::Profile, served: &Served, args: &[&str]) -> Command {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command.args(["-p", &terminal_acceptance_tests::sandbox_policy(profile.home())]);
        command.arg(agent_binary::path());
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new(agent_binary::path());
    command
        .args(args)
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "dumb")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_TOOL_COMPONENTS", &served.0)
        .current_dir(profile.home().join("workspace"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

const RETAINED_OUTPUT_LIMIT: usize = 1024 * 1024;

struct OwnedAsk(std::process::Child);

impl OwnedAsk {
    fn stop_and_reap(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Drop for OwnedAsk {
    fn drop(&mut self) {
        self.stop_and_reap();
    }
}

struct RetainedOutput {
    bytes: Vec<u8>,
    truncated: bool,
}

fn drain_output(mut reader: impl std::io::Read) -> std::io::Result<RetainedOutput> {
    let mut retained = RetainedOutput {
        bytes: Vec::new(),
        truncated: false,
    };
    let mut buffer = [0_u8; 8192];
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => return Ok(retained),
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let keep = count.min(RETAINED_OUTPUT_LIMIT - retained.bytes.len());
        retained.bytes.extend_from_slice(&buffer[..keep]);
        retained.truncated |= keep < count;
    }
}

fn bounded_output(mut command: Command, bound: Duration) -> Output {
    let mut child = OwnedAsk(command.spawn().expect("the actual isolated saved ask starts"));
    let stdout = child.0.stdout.take().expect("captured ask stdout");
    let stderr = child.0.stderr.take().expect("captured ask stderr");
    let out = std::thread::spawn(move || drain_output(stdout));
    let err = std::thread::spawn(move || drain_output(stderr));
    let deadline = Instant::now() + bound;
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("the owned ask remains waitable") {
            break status;
        }
        if Instant::now() >= deadline {
            child.stop_and_reap();
            let stdout = out.join().expect("stdout reader").expect("actual ask stdout");
            let stderr = err.join().expect("stderr reader").expect("actual ask stderr");
            panic!(
                "saved ask exceeded its bound: stdout_truncated={} stderr_truncated={} stdout={} stderr={}",
                stdout.truncated,
                stderr.truncated,
                String::from_utf8_lossy(&stdout.bytes),
                String::from_utf8_lossy(&stderr.bytes)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = out.join().expect("stdout reader").expect("actual ask stdout");
    let stderr = err.join().expect("stderr reader").expect("actual ask stderr");
    assert!(
        !stdout.truncated && !stderr.truncated,
        "saved ask exceeded fixture retention: stdout_truncated={} stderr_truncated={} stdout={} stderr={}",
        stdout.truncated,
        stderr.truncated,
        String::from_utf8_lossy(&stdout.bytes),
        String::from_utf8_lossy(&stderr.bytes)
    );
    Output {
        status,
        stdout: stdout.bytes,
        stderr: stderr.bytes,
    }
}

fn model_tool_result(request: &serde_json::Value, call: &str) -> String {
    request["messages"]
        .as_array()
        .expect("actual model messages")
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == call)
        .unwrap_or_else(|| panic!("the exact tool result {call} is missing: {request}"))["content"]
        .as_str()
        .expect("actual tool result text")
        .to_owned()
}

fn write_settings(profile: &terminal_acceptance_tests::Profile, settings: impl FnOnce(&mut serde_json::Value)) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut value = serde_json::from_slice(&std::fs::read(&path).expect("isolated settings")).expect("settings JSON");
    settings(&mut value);
    std::fs::write(path, value.to_string()).expect("isolated settings are writable");
}

type SearchCall = (&'static str, Value, &'static str);

fn provider(calls: &[SearchCall]) -> terminal_acceptance_tests::Provider {
    let mut replies: Vec<_> = calls
        .iter()
        .map(|(id, arguments, _)| terminal_acceptance_tests::Reply::Tool {
            id,
            name: "grep_files",
            arguments: arguments.clone(),
        })
        .collect();
    replies.push(terminal_acceptance_tests::Reply::Text("FILE_SEARCH_CONTRACT_COMPLETE"));
    terminal_acceptance_tests::Provider::new(replies)
}

fn grant_roots(profile: &terminal_acceptance_tests::Profile, roots: &[&Path]) {
    let workspace = profile.home().join("workspace").canonicalize().unwrap();
    let mut targets = std::collections::BTreeMap::new();
    targets.insert("*".to_owned(), json!("deny"));
    targets.insert("/*".to_owned(), json!("deny"));
    for root in roots {
        let canonical = root.canonicalize().expect("the explicitly authorized root exists");
        let path = canonical.to_str().expect("fixture paths are UTF-8");
        targets.insert(path.to_owned(), json!("allow"));
        targets.insert(format!("{path}/**"), json!("allow"));
        if let Ok(relative) = canonical.strip_prefix(&workspace) {
            let relative = relative.to_str().expect("fixture rule paths are UTF-8");
            if relative.is_empty() {
                targets.insert(".".to_owned(), json!("allow"));
                targets.insert("**".to_owned(), json!("allow"));
            } else {
                targets.insert(relative.to_owned(), json!("allow"));
                targets.insert(format!("{relative}/**"), json!("allow"));
            }
        }
    }
    write_settings(profile, |settings| {
        settings["permission_mode"] = json!("ask");
        settings["permission"] = json!({"grep_files":targets});
    });
}

fn run_search_calls(
    profile: &terminal_acceptance_tests::Profile,
    served: &Served,
    provider: &terminal_acceptance_tests::Provider,
    calls: &[SearchCall],
) -> Vec<String> {
    provider.retain_requests(profile);
    let output = bounded_output(
        local_command(
            profile,
            served,
            &["ask", "--json", "Perform exactly the supplied read-only file searches."],
        ),
        ASK_BOUND,
    );
    std::fs::write(
        profile.home().join("search-stdout.internal.trogonai.md"),
        &output.stdout,
    )
    .expect("retained stdout");
    std::fs::write(
        profile.home().join("search-stderr.internal.trogonai.md"),
        &output.stderr,
    )
    .expect("retained stderr");
    assert!(
        output.status.success(),
        "status={:?} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).expect("actual saved ask JSON");
    assert!(result.get("error").is_none(), "{result}");
    assert_eq!(result["final_output"], "FILE_SEARCH_CONTRACT_COMPLETE", "{result}");
    assert_eq!(provider.request_count(), calls.len() + 1, "no implicit model retry");
    let first = provider.request(0);
    let spec = first["tools"]
        .as_array()
        .expect("the actual registered catalog")
        .iter()
        .find(|tool| tool["function"]["name"] == "grep_files")
        .expect("the shipped grep tool is offered");
    let description = spec["function"]["description"].as_str().expect("tool description");
    assert!(description.contains("a regular expression, as rg does"), "{spec}");
    assert!(description.contains("literal text when regex is false"), "{spec}");
    let recorded = result["tool_calls"].as_array().expect("actual final tool statuses");
    assert_eq!(recorded.len(), calls.len(), "{result}");
    let mut bodies = Vec::new();
    for (index, (id, arguments, status)) in calls.iter().enumerate() {
        assert_eq!(recorded[index]["name"], "grep_files");
        assert_eq!(recorded[index]["status"], *status, "{result}");
        let request = provider.request(index + 1);
        let offered_call = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|message| message.get("tool_calls").and_then(Value::as_array))
            .flatten()
            .find(|call| call["id"] == *id)
            .unwrap_or_else(|| panic!("the actual model history retains call {id}: {request}"));
        assert_eq!(offered_call["function"]["name"], "grep_files");
        let actual_arguments: Value = serde_json::from_str(
            offered_call["function"]["arguments"]
                .as_str()
                .expect("actual call arguments"),
        )
        .expect("actual call argument JSON");
        assert_eq!(&actual_arguments, arguments);
        bodies.push(model_tool_result(&request, id));
    }
    assert!(profile.has_committed_turn(), "the actual saved turn is committed");
    bodies
}

fn corpus(profile: &terminal_acceptance_tests::Profile) {
    let workspace = profile.home().join("workspace");
    std::fs::create_dir_all(workspace.join("allowed")).unwrap();
    std::fs::create_dir_all(workspace.join("private")).unwrap();
    std::fs::create_dir_all(profile.home().join("external")).unwrap();
    std::fs::create_dir_all(profile.home().join("unapproved")).unwrap();
    std::fs::write(workspace.join("allowed/local.txt"), "SEARCH_LOCAL\n").unwrap();
    std::fs::write(workspace.join("private/secret.txt"), "SEARCH_PRIVATE\n").unwrap();
    std::fs::write(profile.home().join("external/local.txt"), "SEARCH_EXTERNAL_LOCAL\n").unwrap();
    std::fs::write(
        profile.home().join("unapproved/secret.txt"),
        "SEARCH_EXTERNAL_PRIVATE\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("local.txt", workspace.join("allowed/internal.txt")).unwrap();
    std::os::unix::fs::symlink("../private/secret.txt", workspace.join("allowed/escape.txt")).unwrap();
    std::os::unix::fs::symlink("local.txt", profile.home().join("external/internal.txt")).unwrap();
    std::os::unix::fs::symlink("../unapproved/secret.txt", profile.home().join("external/escape.txt")).unwrap();
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn component_file_search_keeps_discovered_aliases_inside_the_explicit_narrow_grant() {
    let served = Served::components();
    let calls = [
        ("narrow-walk", json!({"path":"allowed","pattern":"SEARCH_"}), "success"),
        (
            "narrow-private",
            json!({"path":"private/secret.txt","pattern":"SEARCH_"}),
            "error",
        ),
        (
            "narrow-external",
            json!({"path":"../external/local.txt","pattern":"SEARCH_"}),
            "error",
        ),
    ];
    let provider = provider(&calls);
    let profile = terminal_acceptance_tests::Profile::new("file-search-narrow", Some(provider.url()), false);
    corpus(&profile);
    grant_roots(&profile, &[&profile.home().join("workspace/allowed")]);
    let bodies = run_search_calls(&profile, &served, &provider, &calls);
    assert!(
        trogonai_harness_contracts::is_permission_denied(&bodies[1]),
        "{}",
        bodies[1]
    );
    assert!(
        trogonai_harness_contracts::is_permission_denied(&bodies[2]),
        "{}",
        bodies[2]
    );
    assert!(bodies[0].contains("allowed/local.txt:1: SEARCH_LOCAL"), "{}", bodies[0]);
    assert!(
        !bodies[0].contains("allowed/internal.txt:1: SEARCH_LOCAL"),
        "{}",
        bodies[0]
    );
    assert!(
        !bodies[0].contains("SEARCH_PRIVATE"),
        "a discovered alias escaped its explicit root grant: {}",
        bodies[0]
    );
    assert!(!bodies[0].contains("SEARCH_EXTERNAL"), "{}", bodies[0]);
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn component_file_search_retains_cross_subdirectory_aliases_under_a_broad_workspace_grant() {
    let served = Served::components();
    let calls = [
        ("broad-walk", json!({"path":"allowed","pattern":"SEARCH_"}), "success"),
        (
            "broad-external",
            json!({"path":"../external/local.txt","pattern":"SEARCH_"}),
            "error",
        ),
    ];
    let provider = provider(&calls);
    let profile = terminal_acceptance_tests::Profile::new("file-search-broad", Some(provider.url()), false);
    corpus(&profile);
    grant_roots(&profile, &[&profile.home().join("workspace")]);
    let bodies = run_search_calls(&profile, &served, &provider, &calls);
    assert!(
        trogonai_harness_contracts::is_permission_denied(&bodies[1]),
        "{}",
        bodies[1]
    );
    for (expected, through_a_link) in [
        ("allowed/local.txt:1: SEARCH_LOCAL", false),
        ("allowed/internal.txt:1: SEARCH_LOCAL", true),
        ("allowed/escape.txt:1: SEARCH_PRIVATE", true),
    ] {
        assert_eq!(
            bodies[0].contains(expected),
            !through_a_link,
            "{expected}: {}",
            bodies[0]
        );
    }
    assert!(!bodies[0].contains("SEARCH_EXTERNAL"), "{}", bodies[0]);
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn component_file_search_retains_internal_aliases_inside_an_explicit_external_root_grant() {
    let served = Served::components();
    let calls = [
        (
            "external-direct",
            json!({"path":"../external/local.txt","pattern":"SEARCH_"}),
            "success",
        ),
        (
            "external-walk",
            json!({"path":"../external","pattern":"SEARCH_"}),
            "success",
        ),
        (
            "external-denied",
            json!({"path":"../unapproved/secret.txt","pattern":"SEARCH_"}),
            "error",
        ),
    ];
    let provider = provider(&calls);
    let profile = terminal_acceptance_tests::Profile::new("file-search-external", Some(provider.url()), false);
    corpus(&profile);
    grant_roots(&profile, &[&profile.home().join("external")]);
    let bodies = run_search_calls(&profile, &served, &provider, &calls);
    assert!(bodies[0].contains("SEARCH_EXTERNAL_LOCAL"), "{}", bodies[0]);
    assert!(
        trogonai_harness_contracts::is_permission_denied(&bodies[2]),
        "{}",
        bodies[2]
    );
    for (suffix, through_a_link) in [
        ("/external/local.txt:1: SEARCH_EXTERNAL_LOCAL", false),
        ("/external/internal.txt:1: SEARCH_EXTERNAL_LOCAL", true),
    ] {
        assert_eq!(bodies[1].contains(suffix), !through_a_link, "{suffix}: {}", bodies[1]);
    }
    assert!(!bodies[1].contains("SEARCH_EXTERNAL_PRIVATE"), "{}", bodies[1]);
    assert!(!bodies[1].contains("SEARCH_PRIVATE"), "{}", bodies[1]);
}

struct RestoreReadable(std::path::PathBuf);

impl Drop for RestoreReadable {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o600));
    }
}

/// Whether mode `000` stops this user reading a file. It does not stop root, or
/// anything else that may override file permissions, which is common in
/// containers and cloud sandboxes.
fn mode_000_blocks_reads() -> bool {
    let probe = tempfile::NamedTempFile::new().expect("a probe file");
    std::fs::set_permissions(probe.path(), std::fs::Permissions::from_mode(0o000)).expect("the probe mode");
    match std::fs::File::open(probe.path()) {
        Ok(_) => false,
        Err(error) => {
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
            true
        }
    }
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn component_file_search_distinguishes_literal_negative_unreadable_and_oversized_outcomes() {
    let served = Served::components();
    let mut calls = vec![
        (
            "outcome-literal",
            json!({"path":"literal.txt","pattern":"alpha["}),
            "success",
        ),
        (
            "outcome-negative",
            json!({"path":"literal.txt","pattern":"NO_SUCH_LITERAL"}),
            "success",
        ),
        (
            "outcome-oversized",
            json!({"path":"oversized.txt","pattern":"alpha["}),
            "success",
        ),
    ];
    // Last, so that the other calls keep their places when it is left out.
    let unreadable_case = mode_000_blocks_reads();
    if unreadable_case {
        calls.push((
            "outcome-unreadable",
            json!({"path":"unreadable.txt","pattern":"alpha["}),
            "error",
        ));
    } else {
        eprintln!(
            "SKIPPED: the unreadable-file case of this test cannot run as this user, who reads mode 000 files \
             (root, for example). The literal, negative and oversized cases still run."
        );
    }
    let provider = provider(&calls);
    let profile = terminal_acceptance_tests::Profile::new("file-search-outcomes", Some(provider.url()), false);
    let workspace = profile.home().join("workspace");
    std::fs::write(workspace.join("literal.txt"), "alpha[ literal\nalphaX not literal\n").unwrap();
    let unreadable = workspace.join("unreadable.txt");
    std::fs::write(&unreadable, "alpha[ PRIVATE_UNREADABLE\n").unwrap();
    let _restore_readable = RestoreReadable(unreadable.clone());
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
    let mut oversized = vec![b'x'; 10 * 1024 * 1024 + 1];
    let prefix = b"alpha[ PRIVATE_OVERSIZED\n";
    oversized[..prefix.len()].copy_from_slice(prefix);
    std::fs::write(workspace.join("oversized.txt"), oversized).unwrap();
    grant_roots(&profile, &[&workspace]);
    let bodies = run_search_calls(&profile, &served, &provider, &calls);
    assert!(bodies[0].contains("literal.txt:1: alpha[ literal"), "{}", bodies[0]);
    assert!(!bodies[0].contains("alphaX"), "the bracket is literal: {}", bodies[0]);
    assert_eq!(bodies[1], "[grep] no matches for NO_SUCH_LITERAL\n");
    // The host says only that it skipped content, not which file or why, so
    // the component cannot name the size limit.
    let skipped_note = "... results may be incomplete; the search stopped at a host limit or skipped content";
    assert!(bodies[2].contains(skipped_note), "{}", bodies[2]);
    assert!(bodies[2].contains("[grep] no matches for alpha["), "{}", bodies[2]);
    assert!(
        !bodies[2].contains("PRIVATE_OVERSIZED"),
        "the acquired prefix must be rolled back: {}",
        bodies[2]
    );
    assert!(
        !bodies[2].contains("could not be read"),
        "a size omission is not an unreadable file: {}",
        bodies[2]
    );
    if unreadable_case {
        let denied = &bodies[3];
        assert!(denied.contains("Operating system denied filesystem access"), "{denied}");
        assert!(denied.contains("AccessDenied"), "{denied}");
        assert!(
            !trogonai_harness_contracts::is_permission_denied(denied),
            "this is a real read failure after authorization: {denied}"
        );
        assert!(!denied.contains("no matches"), "{denied}");
        assert!(!denied.contains("PRIVATE_UNREADABLE"), "{denied}");
    }
}

#[test]
#[cfg_attr(trogonai_missing_tool_components, ignore = "needs the tool components")]
fn component_file_search_standard_relative_rules_preserve_allows_and_deny_alias_targets() {
    let served = Served::components();
    for broad in [false, true] {
        // With `broad`, the call names a root the rules allow and a rule denies
        // a directory inside it. The gate admits the call by its root, so the
        // deny holds only because each file the walk opens is judged again by
        // the core's gate lent to the host.
        let calls = [
            (
                "relative-local",
                json!({"path":"allowed/local.txt","pattern":"SEARCH_"}),
                "success",
            ),
            (
                "relative-walk",
                json!({"path":if broad { "." } else { "allowed" },"pattern":"SEARCH_"}),
                "success",
            ),
            (
                "relative-private",
                json!({"path":"private/secret.txt","pattern":"SEARCH_"}),
                "error",
            ),
            (
                "relative-alias",
                json!({"path":"allowed/escape.txt","pattern":"SEARCH_"}),
                "error",
            ),
        ];
        let provider = provider(&calls);
        let label = if broad {
            "file-search-relative-broad-deny"
        } else {
            "file-search-relative-narrow"
        };
        let profile = terminal_acceptance_tests::Profile::new(label, Some(provider.url()), false);
        corpus(&profile);
        write_settings(&profile, |settings| {
            settings["permission_mode"] = json!("ask");
            settings["permission"] = if broad {
                json!({"grep_files":{"*":"allow","private/**":"deny"}})
            } else {
                json!({"grep_files":{"*":"deny","allowed/**":"allow","private/**":"deny"}})
            };
        });
        let bodies = run_search_calls(&profile, &served, &provider, &calls);
        assert!(
            bodies[0].contains("allowed/local.txt:1: SEARCH_LOCAL"),
            "broad={broad}: {}",
            bodies[0]
        );
        for (expected, through_a_link) in [
            ("allowed/local.txt:1: SEARCH_LOCAL", false),
            ("allowed/internal.txt:1: SEARCH_LOCAL", true),
        ] {
            assert_eq!(
                bodies[1].contains(expected),
                !through_a_link,
                "broad={broad} {expected}: {}",
                bodies[1]
            );
        }
        assert!(
            !bodies[1].contains("SEARCH_PRIVATE"),
            "a relative deny must beat the directory's broader approval, broad={broad}: {}",
            bodies[1]
        );
        for body in &bodies[2..] {
            assert!(
                trogonai_harness_contracts::is_permission_denied(body),
                "broad={broad}: {body}"
            );
            assert!(!body.contains("SEARCH_PRIVATE"), "broad={broad}: {body}");
        }
    }
}
