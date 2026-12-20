//! Native profile commands must never mutate a linked configuration.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

static NEXT: AtomicUsize = AtomicUsize::new(0);
const ORIGINAL: &str = r#"{"mcp":{"good":{"command":"bridge"}}}"#;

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
            "trogonai-profile-safety-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_modes::create_private_dir_all(root.join(".trogonai-agent")).unwrap();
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
}

impl Drop for Home {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn refuse_linked_profile(kind: &str) {
    for args in [vec!["mcp", "add", "new", "bridge"], vec!["mcp", "remove", "good"]] {
        let home = Home::new();
        let target = home.0.join("peer.json");
        let profile = home.0.join(".trogonai-agent/mcp.json");
        if kind != "dangling" {
            std::fs::write(&target, ORIGINAL).unwrap();
        }
        if kind == "hardlink" {
            std::fs::hard_link(&target, &profile).unwrap();
        } else {
            symlink(&target, &profile).unwrap();
        }
        let before = std::fs::symlink_metadata(&profile).unwrap();
        let output = home.command(&args);
        assert!(
            !output.status.success(),
            "{kind} {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let after = std::fs::symlink_metadata(&profile).unwrap();
        assert_eq!(before.ino(), after.ino());
        assert_eq!(before.file_type().is_symlink(), after.file_type().is_symlink());
        if kind == "dangling" {
            assert!(!target.exists());
        } else {
            assert_eq!(std::fs::read_to_string(&target).unwrap(), ORIGINAL);
        }
    }
}

#[test]
fn native_add_and_remove_refuse_symbolic_profiles() {
    refuse_linked_profile("symlink");
}

#[test]
fn native_add_and_remove_refuse_dangling_profiles() {
    refuse_linked_profile("dangling");
}

#[test]
fn native_add_and_remove_refuse_hardlinked_profiles() {
    refuse_linked_profile("hardlink");
}

#[test]
fn native_mutations_publish_complete_json_without_temporary_files() {
    let home = Home::new();
    let profile = home.0.join(".trogonai-agent/mcp.json");
    std::fs::write(&profile, ORIGINAL).unwrap();
    std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut held = std::fs::File::open(&profile).unwrap();
    let before = std::fs::metadata(&profile).unwrap();
    assert!(home.command(&["mcp", "add", "new", "bridge"]).status.success());
    assert_ne!(
        before.ino(),
        std::fs::metadata(&profile).unwrap().ino(),
        "atomic replacement changes the file identity"
    );
    assert_eq!(std::fs::metadata(&profile).unwrap().mode() & 0o777, 0o600);
    let mut held_bytes = String::new();
    held.read_to_string(&mut held_bytes).unwrap();
    assert_eq!(held_bytes, ORIGINAL);
    let document: serde_json::Value = serde_json::from_slice(&std::fs::read(&profile).unwrap()).unwrap();
    assert!(document["mcp"]["new"].is_object());
    assert!(home.command(&["mcp", "remove", "new"]).status.success());
    let document: serde_json::Value = serde_json::from_slice(&std::fs::read(&profile).unwrap()).unwrap();
    assert!(document["mcp"]["new"].is_null());
    assert!(
        !std::fs::read_dir(home.0.join(".trogonai-agent"))
            .unwrap()
            .any(|entry| entry.unwrap().file_name().to_string_lossy().contains("tmp"))
    );
}

#[test]
fn native_refused_mutations_preserve_readonly_profile_bytes_and_identity() {
    for args in [vec!["mcp", "add", "new", "bridge"], vec!["mcp", "remove", "good"]] {
        let home = Home::new();
        let path = home.0.join(".trogonai-agent/mcp.json");
        std::fs::write(&path, ORIGINAL).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        let before = std::fs::metadata(&path).unwrap();
        let output = home.command(&args);
        assert!(!output.status.success());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), ORIGINAL);
        assert_eq!(before.ino(), std::fs::metadata(&path).unwrap().ino());
        assert!(
            !std::fs::read_dir(home.0.join(".trogonai-agent"))
                .unwrap()
                .any(|entry| entry.unwrap().file_name().to_string_lossy().contains("tmp"))
        );
    }
}

#[test]
fn native_listing_keeps_valid_siblings_and_explains_invalid_entries_safely() {
    let home = Home::new();
    private_modes::write_private(home.0.join(".trogonai-agent/mcp.json"), r#"{"mcp":{"good":{"command":"/nonexistent-profile-fixture"},"bad-shape":42,"remote":{"url":"https://example.test/mcp?token=never-print-this"}}}"#).unwrap();
    let output = home.command(&["mcp", "list"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stdout.contains("good"), "stdout={stdout} stderr={stderr}");
    assert!(stderr.contains("bad-shape") && stderr.contains("remote"), "{stderr}");
    assert!(stderr.contains("type") && stderr.contains("http"), "{stderr}");
    assert!(!stderr.contains("never-print-this"));
}
