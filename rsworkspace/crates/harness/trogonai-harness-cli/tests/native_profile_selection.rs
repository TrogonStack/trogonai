//! Profile selection changes trogonai storage without changing a spawned server's home.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

static NEXT: AtomicUsize = AtomicUsize::new(0);
const ORIGINAL: &[u8] = br#"{"mcp":{"original":{"command":"bridge"}},"future":42}"#;

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    selected: PathBuf,
}

impl Fixture {
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn new() -> Self {
        let scratch = std::env::var_os("TROGONAI_AGENT_TEST_SCRATCH_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .canonicalize()
            .unwrap();
        let root = scratch.join(format!(
            "trogonai-selected-profile-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let home = root.join("real-home");
        std::fs::create_dir_all(&home).unwrap();
        let selected = root.join("chosen-profile");
        Self { root, home, selected }
    }

    fn seed_default(&self) -> PathBuf {
        let dir = self.home.join(".trogonai-agent");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("mcp.json");
        std::fs::write(&path, ORIGINAL).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    fn command(&self, selected: &Path, with_home: bool, args: &[&str]) -> Output {
        self.command_with_trace(selected, with_home, args, false)
    }

    fn command_with_trace(&self, selected: &Path, with_home: bool, args: &[&str], trace: bool) -> Output {
        let mut command = Command::new(agent_binary::path());
        command
            .args(args)
            .env_clear()
            .env("TROGONAI_AGENT_HOME", selected)
            .env("PATH", "/usr/bin:/bin")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .current_dir(&self.root);
        if with_home {
            command.env("HOME", &self.home);
        }
        if trace {
            command.env("TROGONAI_AGENT_TRACE", "1");
        }
        command.output().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn mcp_add_writes_the_selected_profile_and_preserves_default_bytes() {
    let fixture = Fixture::new();
    let default = fixture.seed_default();
    let output = fixture.command(&fixture.selected, true, &["mcp", "add", "new", "bridge"]);
    success(&output);
    assert_eq!(std::fs::read(&default).unwrap(), ORIGINAL);
    let selected: Value =
        serde_json::from_slice(&std::fs::read(fixture.selected.join("mcp.json")).expect("selected MCP configuration"))
            .unwrap();
    assert_eq!(selected["mcp"]["new"]["command"], json!(["bridge"]));
    assert!(!fixture.selected.join(".trogonai-agent").exists());
    assert_eq!(
        std::fs::metadata(&fixture.selected).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn mcp_add_uses_an_explicit_profile_without_home() {
    let fixture = Fixture::new();
    let output = fixture.command(&fixture.selected, false, &["mcp", "add", "standalone", "bridge"]);
    success(&output);
    let selected: Value =
        serde_json::from_slice(&std::fs::read(fixture.selected.join("mcp.json")).expect("selected MCP configuration"))
            .unwrap();
    assert_eq!(selected["mcp"]["standalone"]["command"], json!(["bridge"]));
    assert!(!fixture.home.join(".trogonai-agent").exists());
    assert!(!fixture.selected.join(".trogonai-agent").exists());
}

#[test]
fn unsafe_selected_profiles_refuse_before_changing_default_or_ancestor_bytes() {
    let fixture = Fixture::new();
    let default = fixture.seed_default();
    let linked = fixture.root.join("linked-parent");
    symlink(&fixture.home, &linked).unwrap();
    let regular = fixture.root.join("regular-parent");
    std::fs::write(&regular, b"preserve-parent").unwrap();
    let home_mode = std::fs::metadata(&fixture.home).unwrap().permissions().mode();
    for selected in [
        PathBuf::from("relative-profile"),
        PathBuf::from("/"),
        fixture.home.clone(),
        fixture.root.join("missing/../traversal"),
        linked.join("profile"),
        regular.join("profile"),
    ] {
        let output = fixture.command_with_trace(&selected, true, &["mcp", "add", "new", "bridge"], true);
        assert!(!output.status.success(), "selection={selected:?}");
        assert_eq!(std::fs::read(&default).unwrap(), ORIGINAL);
        assert_eq!(std::fs::read(&regular).unwrap(), b"preserve-parent");
        assert!(!fixture.home.join(".trogonai-agent/logs").exists());
        assert_eq!(
            std::fs::metadata(&fixture.home).unwrap().permissions().mode(),
            home_mode
        );
        assert!(!fixture.home.join("profile").exists());
        assert!(!fixture.root.join("missing").exists());
    }
}

#[test]
fn readonly_selected_profile_listing_creates_neither_profile() {
    let fixture = Fixture::new();
    let selected = fixture.root.join("absent-parent/profile");
    let output = fixture.command(&selected, true, &["mcp", "list"]);
    success(&output);
    assert!(!fixture.root.join("absent-parent").exists());
    assert!(!fixture.home.join(".trogonai-agent").exists());
}

#[test]
fn selected_profile_mcp_child_still_observes_the_actual_home() {
    let fixture = Fixture::new();
    std::fs::create_dir(&fixture.selected).unwrap();
    std::fs::set_permissions(&fixture.selected, std::fs::Permissions::from_mode(0o700)).unwrap();
    let observation = fixture.root.join("observed-home");
    let wire = fixture.root.join("mcp-wire");
    let script = fixture.root.join("observe-home.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf '%s' \"$HOME\" > \"$1\"\nexec /usr/bin/python3 -I -S \"$2\" stdio \"$3\"\n",
    )
    .unwrap();
    let server = fixture::path("mcp_wire_server.py");
    let config = fixture.selected.join("mcp.json");
    std::fs::write(
        &config,
        serde_json::to_vec(&json!({"mcp":{"home-observer":{
            "command":"/bin/sh",
            "args":[script, observation, server, wire]
        }}}))
        .unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    let output = fixture.command(&fixture.selected, true, &["mcp", "list", "--connect"]);
    success(&output);
    assert_eq!(
        std::fs::read_to_string(&observation).expect("selected MCP child must run"),
        fixture.home.to_str().unwrap()
    );
    let wire = std::fs::read_to_string(wire).unwrap();
    assert!(wire.contains("\"method\": \"initialize\""));
    assert!(!fixture.home.join(".trogonai-agent").exists());
}

#[test]
fn nontext_profile_selection_refuses_without_default_fallback() {
    let fixture = Fixture::new();
    let default = fixture.seed_default();
    let mut bytes = fixture.root.join("nontext-profile-").into_os_string().into_vec();
    bytes.push(0xff);
    let selected = PathBuf::from(std::ffi::OsString::from_vec(bytes));
    let output = fixture.command(&selected, true, &["mcp", "add", "new", "bridge"]);
    assert!(!output.status.success());
    assert_eq!(std::fs::read(default).unwrap(), ORIGINAL);
    assert!(!selected.exists());
}

#[test]
fn absent_profile_listing_preserves_untrusted_workspace_facts_without_starting_servers() {
    let fixture = Fixture::new();
    let selected = fixture.root.join("missing-parent/profile");
    let marker = fixture.root.join("must-not-run");
    std::fs::write(
        fixture.root.join(".mcp.json"),
        serde_json::to_vec(&json!({"mcpServers":{
            "workspace-pending":{"command":"/bin/sh","args":["-c",format!("touch {}", marker.display())]},
            "bad-shape":42
        }}))
        .unwrap(),
    )
    .unwrap();
    let output = fixture.command(&selected, true, &["mcp", "list"]);
    success(&output);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stdout.contains("workspace-pending"), "{stdout}");
    assert!(stderr.contains("bad-shape"), "{stderr}");
    assert!(!marker.exists());
    assert!(!fixture.root.join("missing-parent").exists());
    assert!(!fixture.home.join(".trogonai-agent").exists());
}

#[test]
fn native_ask_uses_selected_provider_settings_and_saves_only_selected_sessions() {
    for with_home in [true, false] {
        let fixture = Fixture::new();
        let default = fixture.seed_default();
        let default_settings = fixture.home.join(".trogonai-agent/settings.json");
        let original_settings = br#"{"provider":"must-not-use-default-profile","future":42}"#;
        std::fs::write(&default_settings, original_settings).unwrap();
        let provider = terminal_acceptance_tests::Provider::new(vec![terminal_acceptance_tests::Reply::Text(
            "TROGONAI_SELECTED_PROFILE_REPLY",
        )]);
        std::fs::create_dir(&fixture.selected).unwrap();
        std::fs::set_permissions(&fixture.selected, std::fs::Permissions::from_mode(0o700)).unwrap();
        let settings = json!({
            "context":false,"session_titles":false,"provider":"pty","models":{"pty":"pty/model"},
            "providers":{"pty":{"protocol":"openai-chat-completions","base_url":provider.url(),"auth":{"type":"none"},"tool_choice_mode":"send"}}
        });
        let settings_path = fixture.selected.join("settings.json");
        std::fs::write(&settings_path, serde_json::to_vec(&settings).unwrap()).unwrap();
        std::fs::set_permissions(&settings_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let output = fixture.command(&fixture.selected, with_home, &["ask", "Reply with the fixture marker."]);
        success(&output);
        assert!(String::from_utf8_lossy(&output.stdout).contains("TROGONAI_SELECTED_PROFILE_REPLY"));
        assert_eq!(provider.request_count(), 1);
        assert_eq!(provider.request(0)["model"], "pty/model");
        let sessions = fixture.selected.join("sessions");
        assert!(std::fs::read_dir(sessions).unwrap().next().is_some());
        assert!(!fixture.home.join(".trogonai-agent/sessions").exists());
        assert_eq!(std::fs::read(&default).unwrap(), ORIGINAL);
        assert_eq!(std::fs::read(&default_settings).unwrap(), original_settings);
        assert!(!fixture.selected.join(".trogonai-agent").exists());
    }
}

#[test]
fn mcp_add_creates_only_private_missing_selected_ancestors() {
    let fixture = Fixture::new();
    let selected = fixture.root.join("new-parent/nested/chosen-profile");
    let output = fixture.command(&selected, true, &["mcp", "add", "new", "bridge"]);
    success(&output);
    assert!(selected.join("mcp.json").is_file());
    for directory in [
        fixture.root.join("new-parent"),
        fixture.root.join("new-parent/nested"),
        selected,
    ] {
        assert_eq!(
            std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    assert!(!fixture.home.join(".trogonai-agent").exists());
}

fn hidden_tracing_refuses_before_following_profile_links(args: &[&str]) {
    let fixture = Fixture::new();
    let default = fixture.seed_default();
    let outside = fixture.root.join("outside-trace-root");
    std::fs::create_dir(&outside).unwrap();
    let link = fixture.root.join("trace-linked-parent");
    symlink(&outside, &link).unwrap();
    let output = Command::new(agent_binary::path())
        .args(args)
        .env_clear()
        .env("HOME", &fixture.home)
        .env("TROGONAI_AGENT_HOME", link.join("profile"))
        .env("TROGONAI_AGENT_TRACE", "1")
        .env("PATH", "/usr/bin:/bin")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(!output.status.success(), "unsafe hidden profile must be refused");
    assert!(
        !outside.join("profile").exists(),
        "refused profile created trace state through a link"
    );
    assert_eq!(std::fs::read(default).unwrap(), ORIGINAL);
    assert!(!fixture.home.join(".trogonai-agent/logs").exists());
}

#[test]
fn hidden_terminal_host_refuses_unsafe_profile_before_tracing() {
    hidden_tracing_refuses_before_following_profile_links(&["--trogonai-internal-terminal-host"]);
}

#[test]
fn hidden_tmux_launcher_refuses_unsafe_profile_before_tracing() {
    hidden_tracing_refuses_before_following_profile_links(&[
        "--trogonai-internal-terminal-tmux-launcher",
        "fixture-identity",
    ]);
}
