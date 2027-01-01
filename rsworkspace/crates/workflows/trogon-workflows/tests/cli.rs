#![cfg(unix)]
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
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
test "$*" = 'ask --no-save --no-color --max-duration=600 --permission-mode=ask --deny=* --tools=-shell,-web_fetch --system Reviewer --model example/fast --effort high'
test ! -t 0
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
    let disabled = dir.path().join("disabled");
    fs::rename(&bin, &disabled)?;
    let failed = command.output()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("start trogonai-agent ask"));
    fs::rename(disabled, &bin)?;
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

#[test]
fn cli_disables_ambient_instruction_context_for_event_runs() -> Result<()> {
    let dir = tempdir()?;
    let bin = dir.path().join("trogonai-agent");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
case " $* " in
  *" --config=context=false --no-skills "*) ;;
  *) exit 1 ;;
esac
test "$(/bin/cat)" = 'review new issue'
printf 'review complete'
"#,
    )?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;
    let agents = dir.path().join("profiles.json");
    fs::write(&agents, r#"{"editor":{"system":"Reviewer","model":"example/default"}}"#)?;
    let recipe = dir.path().join("review.workflow.yaml");
    fs::write(
        &recipe,
        r#"
name: review
inputs: {title: prompt}
on:
  source: tracker.issue
  inputs: {title: title}
steps:
  - {type: step, id: draft, agent: editor, prompt: "review {{title}}"}
"#,
    )?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_trogon-workflows"))
        .env("PATH", dir.path())
        .arg("event")
        .arg(recipe)
        .arg("--agents")
        .arg(agents)
        .arg("--journal")
        .arg(dir.path().join("runs"))
        .args(["--id", "delivery"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("missing prompt pipe")?
        .write_all(br#"{"source":"tracker.issue","id":"delivery","payload":{"title":"new issue"},"approval":null}"#)?;
    let result = child.wait_with_output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let outcome: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(outcome["output"], "review complete");
    Ok(())
}

#[test]
fn failed_agent_keeps_stdout_for_reconciliation_without_repeating_dispatch() -> Result<()> {
    assert_uncertain_dispatch("/bin/cat >/dev/null\nprintf 'saved result'\nexit 1", "saved result")
}

#[test]
fn exiting_before_reading_the_prompt_still_requires_reconciliation() -> Result<()> {
    assert_uncertain_dispatch("exit 1", "")
}

fn assert_uncertain_dispatch(script: &str, expected: &str) -> Result<()> {
    let dir = tempdir()?;
    let bin = dir.path().join("trogonai-agent");
    fs::write(&bin, format!("#!/bin/sh\n{script}\n"))?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;
    let agents = dir.path().join("profiles.json");
    fs::write(&agents, r#"{"editor":{"system":"Reviewer","model":"example/default"}}"#)?;
    let file = dir.path().join("recipe.json");
    fs::write(
        &file,
        r#"{"name":"review","steps":[{"type":"step","id":"draft","agent":"editor","prompt":"review"}]}"#,
    )?;
    let journal = dir.path().join("runs");
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-workflows"));
    command
        .env("PATH", dir.path())
        .arg("run")
        .arg(file)
        .arg("--agents")
        .arg(agents)
        .arg("--journal")
        .arg(&journal)
        .args(["--id", "review"]);
    let failed = command.output()?;
    let error = String::from_utf8(failed.stderr)?;
    assert!(error.contains("/draft attempt 1 requires reconciliation"), "{error}");
    let saved = dir.path().join("runs.1.stdout");
    assert_eq!(fs::read_to_string(&saved)?, expected);
    assert_eq!(fs::metadata(&saved)?.permissions().mode() & 0o077, 0);
    fs::remove_file(bin)?;
    let retry = command.output()?;
    assert!(String::from_utf8_lossy(&retry.stderr).contains("/draft attempt 1 is running or requires reconciliation"));
    Ok(())
}

#[test]
fn cli_resumes_a_verified_watch_and_approves_its_exact_result() -> Result<()> {
    let dir = tempdir()?;
    let recipe = dir.path().join("review.yaml");
    let agents = dir.path().join("profiles.json");
    let journal = dir.path().join("journal");
    fs::write(&agents, "{}")?;
    fs::write(
        &recipe,
        r#"
name: review
steps:
  - {type: watch, id: wait, handler: command, config: {command: "exit 1"}}
  - {type: approval, id: gate, prompt: "Approve {{wait.output}}?"}
"#,
    )?;
    let invoke = |action: &str, args: &[&str], input: &str| -> Result<serde_json::Value> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-workflows"));
        command.arg(action);
        if matches!(action, "run" | "resume" | "approve") {
            command.arg(&recipe).arg("--agents").arg(&agents);
        }
        let mut child = command
            .arg("--journal")
            .arg(&journal)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("missing input")?
            .write_all(input.as_bytes())?;
        let result = child.wait_with_output()?;
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        Ok(serde_json::from_slice(&result.stdout)?)
    };
    let waiting = invoke("run", &["--id", "review"], "")?;
    let id = waiting["run_id"].as_str().context("missing ID")?;
    let args = ["--run-id", id];
    assert_eq!(invoke("inspect", &args, "")?, waiting);
    let rev = waiting["pending"][0]["revision"].as_str().context("watch revision")?;
    invoke(
        "signal",
        &["--run-id", id, "--occurrence", "/wait", "--revision", rev],
        r#"{"source":"command","id":"one","payload":{"outcome":"terminal-state","payload":"draft"}}"#,
    )?;
    let gate = invoke("resume", &args, "")?;
    assert_eq!(gate["pending"][0]["kind"]["prompt"], "Approve draft?");
    let rev = gate["pending"][0]["revision"].as_str().context("gate revision")?;
    let result = invoke(
        "approve",
        &["--run-id", id, "--occurrence", "/gate", "--revision", rev],
        "",
    )?;
    assert_eq!(result["output"], "draft");
    assert_eq!(result["status"], "completed");
    Ok(())
}

#[test]
fn manual_file_tool_runs_get_only_the_seeded_workspace_and_no_ambient_context() -> Result<()> {
    let home = tempdir()?;
    fs::create_dir(home.path().join(".trogonai-agent"))?;
    let bin = home.path().join("trogonai-agent");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
test "$PWD" != "$HOME"
test "$1" = --no-additional-dirs
test "$2" = ask
test "$3" = --no-save
test -z "${WORKFLOW_AMBIENT+x}"
test "$(/bin/cat)" = review
test "$(/bin/cat sample.txt)" = example
case " $* " in
  *" --deny=* --tools=only:read_file --allow=read_file --deny=*:/** "*" --config=context=false --no-skills "*) ;;
  *) exit 1 ;;
esac
printf '%s' "$PWD"
"#,
    )?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700))?;
    let agents = home.path().join("profiles.json");
    fs::write(
        &agents,
        r#"{"editor":{"system":"Review","model":"example/default","tools":["read_file"],"workspace_files":{"sample.txt":"example"}}}"#,
    )?;
    let recipe = home.path().join("review.json");
    fs::write(
        &recipe,
        r#"{"name":"review","steps":[{"type":"step","id":"draft","agent":"editor","prompt":"review"}]}"#,
    )?;
    // Bazel names the binary relative to the directory the test starts in.
    let result = Command::new(std::path::absolute(env!("CARGO_BIN_EXE_trogon-workflows"))?)
        .env("PATH", home.path())
        .env("HOME", home.path())
        .env_remove("TROGONAI_AGENT_HOME")
        .env("WORKFLOW_AMBIENT", "present")
        .current_dir(home.path())
        .arg("run")
        .arg(recipe)
        .arg("--agents")
        .arg(agents)
        .arg("--journal")
        .arg(home.path().join("runs"))
        .args(["--id", "review"])
        .output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let outcome: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    let path = outcome["output"].as_str().context("workspace path")?;
    assert!(std::path::Path::new(path).is_absolute());
    assert!(!std::path::Path::new(path).exists());
    Ok(())
}
