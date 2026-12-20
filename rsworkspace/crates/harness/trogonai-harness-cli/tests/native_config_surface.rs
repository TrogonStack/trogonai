//! Public configuration and offline-completion contracts.
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use serde_json::{Value, json};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Home(PathBuf);
impl Home {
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
            .unwrap_or_else(std::env::temp_dir);
        let root = scratch.join(format!(
            "trogonai-config-native-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_modes::create_private_dir_all(root.join(".trogonai-agent")).unwrap();
        std::fs::set_permissions(root.join(".trogonai-agent"), std::fs::Permissions::from_mode(0o700)).unwrap();
        Self(root.canonicalize().unwrap())
    }
    fn command(&self, args: &[&str]) -> Output {
        Command::new(agent_binary::path())
            .args(args)
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", "/usr/bin:/bin")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .current_dir(&self.0)
            .output()
            .unwrap()
    }
    fn settings(&self) -> PathBuf {
        self.0.join(".trogonai-agent/settings.json")
    }
    fn read(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.settings()).unwrap()).unwrap()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn success(output: Output) -> Output {
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn config_schema_is_offline_and_describes_admitted_profile_keys() {
    let home = Home::new();
    let output = success(home.command(&["config", "schema"]));
    let schema: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["collapse_tool_calls"]["type"], "boolean");
    assert_eq!(schema["properties"]["max_tool_result_bytes"]["minimum"], 1024);
    assert!(!home.settings().exists());
}

#[test]
fn config_set_and_unset_preserve_unknown_fields_and_publish_private_atomic_json() {
    let home = Home::new();
    let original = json!({"future_setting":{"kept":true},"collapse_tool_calls":false}).to_string();
    private_modes::write_private(home.settings(), &original).unwrap();
    let mut old = std::fs::File::open(home.settings()).unwrap();
    let inode = std::fs::metadata(home.settings()).unwrap().ino();
    success(home.command(&["config", "set", "collapse_tool_calls", "true"]));
    assert_eq!(home.read()["collapse_tool_calls"], true);
    assert_eq!(home.read()["future_setting"]["kept"], true);
    assert_ne!(std::fs::metadata(home.settings()).unwrap().ino(), inode);
    assert_eq!(std::fs::metadata(home.settings()).unwrap().mode() & 0o777, 0o600);
    let mut held = String::new();
    old.read_to_string(&mut held).unwrap();
    assert_eq!(held, original);
    success(home.command(&["config", "unset", "collapse_tool_calls"]));
    assert!(home.read()["collapse_tool_calls"].is_null());
    assert_eq!(home.read()["future_setting"]["kept"], true);
}

#[test]
fn config_refuses_dedicated_authority_and_invalid_values_without_writing() {
    let home = Home::new();
    private_modes::write_private(home.settings(), "{\"future\":42}").unwrap();
    let original = std::fs::read(home.settings()).unwrap();
    for (key, value) in [
        ("permission_mode", "full-access"),
        ("review_model", "rust/test1"),
        ("provider", "gateway"),
        ("models.gateway", "rust/test1"),
        ("credential_source", "stored"),
        ("workspaces", "{}"),
        ("mcp", "{}"),
        ("unknown", "true"),
        ("max_tool_result_bytes", "1023"),
        ("collapse_tool_calls", "1"),
        ("theme", "../bad"),
        ("theme", ".."),
        ("theme", "bad theme"),
    ] {
        let output = home.command(&["config", "set", key, value]);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{key}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read(home.settings()).unwrap(), original, "{key}");
    }
}

#[test]
fn canonical_group_values_override_legacy_children_without_losing_siblings() {
    let home = Home::new();
    private_modes::write_private(home.settings(),json!({"notifications":{"turn_end":false,"max":true,"future":7},"sound":{"turn_end":true},"statusLine":{"context":false,"future":9}}).to_string()).unwrap();
    success(home.command(&["config", "set", "sound.turn_end", "false"]));
    let value = home.read();
    assert_eq!(value["sound"]["turn_end"], false);
    assert!(value["notifications"]["turn_end"].is_null());
    assert_eq!(value["notifications"]["max"], true);
    assert_eq!(value["notifications"]["future"], 7);
    success(home.command(&["config", "set", "status_line.context", "true"]));
    let value = home.read();
    assert_eq!(value["status_line"]["context"], true);
    assert_eq!(value["statusLine"]["future"], 9);
}

#[test]
fn offline_completion_does_not_require_or_create_a_profile() {
    let home = Home::new();
    std::fs::remove_dir(home.0.join(".trogonai-agent")).unwrap();
    for shell in ["bash", "zsh", "fish"] {
        let output = Command::new(agent_binary::path())
            .args(["completion", shell])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&home.0)
            .output()
            .unwrap();
        let output = success(output);
        let script = String::from_utf8(output.stdout).unwrap();
        assert!(
            script.contains("config") && script.contains("collapse_tool_calls"),
            "{shell}: {script}"
        );
        assert!(!home.0.join(".trogonai-agent").exists());
    }
}

#[test]
fn safe_get_and_list_resolve_layers_without_exposing_unknown_values_or_mutating() {
    let home = Home::new();
    let global = json!({"collapse_tool_calls":false,"future_key":{"opaque":"MUST_NOT_BE_PRINTED"},"provider":{"secret":"MUST_NOT_BE_PRINTED"}});
    // A valid dedicated field is preserved but never emitted by the safe key list.
    let global = {
        let mut value = global;
        value["provider"] = json!("gateway");
        value
    };
    private_modes::write_private(home.settings(), global.to_string()).unwrap();
    std::fs::write(
        home.0.join(".trogonai-agent.json"),
        json!({"context":false}).to_string(),
    )
    .unwrap();
    let original = std::fs::read(home.settings()).unwrap();
    let output = success(home.command(&["config", "get", "context", "--json"]));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["entries"][0]["value"], false);
    assert_eq!(result["entries"][0]["origin"], "project");
    let output = success(home.command(&["config", "list", "--json"]));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("MUST_NOT_BE_PRINTED"));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        result["unknown_keys"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "future_key")
    );
    assert_eq!(std::fs::read(home.settings()).unwrap(), original);
}

/// How to get the real shells the completion tests run.
const INSTALL_SHELLS: &str = "run `mise run github:workflows:ci-cargo:install-test-shells` and put its bin directory (rsworkspace/target/test-shells/bin, or $TROGONAI_TEST_SHELLS_DIR/bin when that is set) on PATH";

/// Set where the shells are installed first (CI runs `INSTALL_SHELLS`), so a
/// missing shell fails the test instead of skipping it.
const REQUIRE_SHELLS: &str = "TROGONAI_REQUIRE_TEST_SHELLS";

/// Whether the real `shell` runs here. A machine without it skips the test
/// with the reason on stderr (libtest cannot report a test as skipped from
/// inside it), unless `REQUIRE_SHELLS` is set: there a missing shell fails.
/// A shell that is present but does not run always fails.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn shell_runs(shell: &str) -> Result<bool, String> {
    match Command::new(shell).arg("--version").output() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && std::env::var_os(REQUIRE_SHELLS).is_none() => {
            eprintln!(
                "skipping {shell}: not installed here ({error}); {INSTALL_SHELLS}, or set {REQUIRE_SHELLS}=1 to fail instead"
            );
            Ok(false)
        }
        Err(error) => Err(format!("{shell} is required: {error}; {INSTALL_SHELLS}")),
    }
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn generated_scripts_execute_in_their_real_shells_without_a_profile() {
    let home = Home::new();
    std::fs::remove_dir(home.0.join(".trogonai-agent")).unwrap();
    for shell in ["bash", "zsh", "fish"] {
        if !shell_runs(shell).unwrap() {
            continue;
        }
        let script = success(home.command(&["completion", shell])).stdout;
        let path = home.0.join(format!("completion.{shell}"));
        std::fs::write(&path, script).unwrap();
        let probe = match shell {
            "bash" => {
                "source \"$1\"; COMP_WORDS=(trogonai-agent config set collapse_tool_calls ''); COMP_CWORD=4; _trogonai; printf '%s\\n' \"${COMPREPLY[@]}\""
            }
            "zsh" => {
                "compdef() { :; }; compadd() { shift; printf '%s\\n' \"$@\"; }; source \"$1\"; words=(trogonai-agent config set collapse_tool_calls ''); CURRENT=5; _trogonai"
            }
            _ => "source $argv[1]; complete --do-complete 'trogonai-agent config set collapse_tool_calls '",
        };
        let mut command = Command::new(shell);
        command.args(if shell == "fish" {
            vec!["--no-config", "-c", probe, "--"]
        } else {
            vec!["-f", "-c", probe, "--"]
        });
        command
            .arg(&path)
            .env_clear()
            .env("HOME", &home.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .current_dir(&home.0);
        let output = success(
            command
                .output()
                .map_err(|error| format!("{shell} is required: {error}; {INSTALL_SHELLS}"))
                .unwrap(),
        );
        assert!(
            output.stderr.is_empty(),
            "{shell}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let candidates = String::from_utf8(output.stdout).unwrap();
        assert!(
            candidates.lines().any(|line| line.split('\t').next() == Some("true")),
            "{shell}: {candidates}"
        );
        assert!(
            candidates.lines().any(|line| line.split('\t').next() == Some("false")),
            "{shell}: {candidates}"
        );
    }
    assert!(!home.0.join(".trogonai-agent").exists());
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn fish_completes_attached_and_separate_config_assignment_values() {
    if !shell_runs("fish").unwrap() {
        return;
    }
    let home = Home::new();
    let path = home.0.join("completion.fish");
    std::fs::write(&path, success(home.command(&["completion", "fish"])).stdout).unwrap();
    for query in [
        "trogonai-agent --config=collapse_tool_calls=",
        "trogonai-agent --config collapse_tool_calls=",
    ] {
        let output = success(
            Command::new("fish")
                .args([
                    "--no-config",
                    "-c",
                    "source $argv[1]; complete --do-complete $argv[2]",
                    "--",
                ])
                .arg(&path)
                .arg(query)
                .env_clear()
                .env("HOME", &home.0)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .output()
                .map_err(|error| format!("fish is required: {error}; {INSTALL_SHELLS}"))
                .unwrap(),
        );
        let candidates = String::from_utf8(output.stdout).unwrap();
        for value in ["true", "false"] {
            assert!(
                candidates.lines().any(|line| line
                    .split('\t')
                    .next()
                    .is_some_and(|candidate| candidate.ends_with(&format!("collapse_tool_calls={value}")))),
                "{query}: {candidates}"
            );
        }
    }
}
