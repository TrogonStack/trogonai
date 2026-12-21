#![cfg(unix)]
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use anyhow::Result;
use tempfile::tempdir;

#[test]
fn cli_invokes_the_selected_profile_and_passes_untrusted_text_only_on_stdin() -> Result<()> {
    let dir = tempdir()?;
    let bin = dir.path().join("trogonai-agent");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
test "$1" = ask
test "$*" = 'ask --no-save --no-color --max-duration=600 --permission-mode=ask --deny=* --tools=-shell --system Reviewer --model example/fast --effort high'
test "$(/bin/cat)" = '--full-access {{task}}'
printf 'review complete'
"#,
    )?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;
    let agents = dir.path().join("profiles.json");
    fs::write(
        &agents,
        r#"{"editor":{"system":"Reviewer","model":"example/default","allowed_models":["example/fast"]}}"#,
    )?;
    let file = dir.path().join("review.workflow.json");
    fs::write(
        &file,
        r#"{"name":"review","inputs":{"task":"prompt"},"steps":[{"type":"step","id":"draft","agent":"editor","prompt":"{{task}}","modelId":"example/fast","effortLevel":"high"}]}"#,
    )?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-workflows"));
    command
        .env("PATH", dir.path())
        .arg("run")
        .arg(file)
        .arg("--agents")
        .arg(&agents)
        .arg("--journal")
        .arg(dir.path().join("runs"))
        .args(["--id", "review", "--inputs", r#"{"task":"--full-access {{task}}"}"#]);
    let result = command.output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let value: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(value["output"], "review complete");
    fs::remove_file(bin)?;
    assert_eq!(command.output()?.stdout, result.stdout);
    fs::write(&agents, r#"{"editor":{"system":"Reviewer","model":"example/default"}}"#)?;
    assert!(!command.output()?.status.success());
    Ok(())
}
