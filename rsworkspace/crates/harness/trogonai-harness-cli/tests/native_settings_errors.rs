//! A mistake in the settings file is reported to the person who made it.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;
use std::process::{Command, Stdio};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

struct Home(PathBuf);

impl Home {
    fn with_settings(name: &str, settings: &str) -> Self {
        let path = std::env::temp_dir()
            .canonicalize()
            .expect("the temporary directory exists")
            .join(format!("trogonai-settings-errors-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let profile = path.join(".trogonai-agent");
        private_modes::create_private_dir_all(&profile).unwrap();
        let file = profile.join("settings.json");
        // The loader refuses a settings file other accounts can write.
        private_modes::write_private(&file, settings).unwrap();
        Self(path)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn run(home: &Home, args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(agent_binary::path())
        .args(args)
        .env_clear()
        .env("HOME", &home.0)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(&home.0)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

const UNKNOWN_PROVIDER_FIELD: &str =
    r#"{"providers":{"wire":{"base_url":"http://127.0.0.1:9/v1","no_such_field":true}}}"#;

#[test]
fn a_provider_setting_nobody_reads_ends_acp_with_a_message_not_a_panic() {
    let home = Home::with_settings("acp", UNKNOWN_PROVIDER_FIELD);
    let (code, stderr) = run(&home, &["acp"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.starts_with("trogonai-agent: settings: "), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn a_provider_setting_nobody_reads_ends_ask_with_a_message_not_a_panic() {
    let home = Home::with_settings("ask", UNKNOWN_PROVIDER_FIELD);
    let (code, stderr) = run(&home, &["ask", "hello"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.starts_with("trogonai-agent: settings: "), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}
