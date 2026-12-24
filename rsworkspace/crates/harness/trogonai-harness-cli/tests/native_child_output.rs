//! Real CLI capture and retained child-output review across process boundaries.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::fs;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use trogon_std::env::{ReadEnv, SystemEnv};
use trogonai_harness_text::base64;
use trogonai_harness_types::ContentHash;

#[path = "support/agent_binary.rs"]
mod agent_binary;

static NEXT: AtomicU64 = AtomicU64::new(0);
const GIT: &str = "/usr/bin/git";
const OUTPUT_ID: &str = "cli-retained-output";
const VALIDATION_POLICY: &str = "operator-fixture-validation";
const CHANGED: &[u8] = b"retained CLI child output\n";

type ParentState = (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);

struct Fixture {
    root: PathBuf,
    profile: PathBuf,
    registry: PathBuf,
    parent: PathBuf,
    child: PathBuf,
    marker: PathBuf,
    base: String,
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
        let root = loop {
            let root = scratch.join(format!(
                "trogonai-cli-child-output-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => break root,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("private Git fixture root: {error}"),
            }
        };
        let profile = root.join("profile");
        let registry = root.join("evidence");
        let parent = root.join("parent");
        let child = root.join("child");
        for directory in [&profile, &registry, &parent] {
            fs::DirBuilder::new().mode(0o700).create(directory).unwrap();
        }
        git(&parent, &["init", "--initial-branch=parent"]);
        fs::write(parent.join("shared.txt"), b"base\n").unwrap();
        fs::write(parent.join("binary.dat"), b"\0base\xff").unwrap();
        git(&parent, &["add", "."]);
        git(&parent, &["commit", "-m", "fixture base"]);
        let base = String::from_utf8(git(&parent, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        git(&parent, &["worktree", "add", "--detach", text(&child), &base]);
        assert_ne!(parent.canonicalize().unwrap(), child.canonicalize().unwrap());
        assert_eq!(
            git(&child, &["rev-parse", "HEAD"]),
            git(&parent, &["rev-parse", "HEAD"])
        );
        fs::write(child.join("shared.txt"), CHANGED).unwrap();
        fs::write(child.join("binary.dat"), b"\0child\xfe").unwrap();
        let marker = root.join("actual-validation");
        Self {
            root,
            profile,
            registry,
            parent,
            child,
            marker,
            base,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(agent_binary::path());
        command
            .args(args)
            .env_clear()
            .envs(coverage_profile())
            .env("HOME", &self.root)
            .env("TROGONAI_AGENT_HOME", &self.profile)
            .env("PATH", "/usr/bin:/bin")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .current_dir(&self.parent);
        command
    }

    fn capture(&self) -> Output {
        bounded(self.command(&[
            "child-output",
            "capture",
            "--registry",
            text(&self.registry),
            "--id",
            OUTPUT_ID,
            "--parent",
            text(&self.parent),
            "--child",
            text(&self.child),
            "--base",
            &self.base,
            "--validation-policy",
            VALIDATION_POLICY,
            "--json",
            "--",
            "/bin/sh",
            "-c",
            "printf actual-validation; printf validated > \"$1\"",
            "fixture-validation",
            text(&self.marker),
        ]))
    }

    fn review(&self, limit: &str) -> Output {
        bounded(self.command(&[
            "child-output",
            "review",
            "--registry",
            text(&self.registry),
            "--id",
            OUTPUT_ID,
            "--max-bytes",
            limit,
            "--json",
        ]))
    }

    fn parent_state(&self) -> ParentState {
        (
            git(&self.parent, &["rev-parse", "HEAD"]),
            fs::read(self.parent.join(".git/index")).unwrap(),
            git(&self.parent, &["for-each-ref", "--format=%(refname) %(objectname)"]),
            git(&self.parent, &["status", "--porcelain=v1", "--ignored", "-uall"]),
            fs::read(self.parent.join("shared.txt")).unwrap(),
            fs::read(self.parent.join("binary.dat")).unwrap(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).expect("remove only this disposable Git fixture");
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn bounded(mut command: Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = Running(command.spawn().expect("actual shipped CLI starts"));
    let stdout = child.0.stdout.take().unwrap();
    let stderr = child.0.stderr.take().unwrap();
    let read = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.by_ref().take(2 * 1024 * 1024 + 1).read_to_end(&mut bytes).unwrap();
            assert!(bytes.len() <= 2 * 1024 * 1024, "CLI output exceeded fixture budget");
            bytes
        })
    };
    let stdout = read(Box::new(stdout));
    let stderr = read(Box::new(stderr));
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "actual CLI operation exceeded finite fixture deadline"
        );
        thread::sleep(Duration::from_millis(10));
    };
    Output {
        status,
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
    }
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let mut command = Command::new(GIT);
    command
        .env_clear()
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture",
        ])
        .current_dir(root)
        .args(args);
    let output = bounded(command);
    assert!(output.status.success(), "real fixture Git failed: {output:?}");
    output.stdout
}

/// Where a coverage run wants each child to write its profile. Without the name
/// a child writes it into the checkout these tests compare.
fn coverage_profile() -> Option<(String, String)> {
    let name = "LLVM_PROFILE_FILE";
    SystemEnv.var(name).ok().map(|path| (name.to_owned(), path))
}

fn text(path: &Path) -> &str {
    path.to_str().expect("fixture paths are UTF-8")
}

fn success(output: Output) -> Value {
    assert!(output.status.success(), "actual CLI failed: {output:?}");
    serde_json::from_slice(&output.stdout).expect("successful CLI command returns its JSON contract")
}

fn section_bytes(section: &Value) -> Vec<u8> {
    assert_eq!(section["encoding"], "base64");
    let bytes = base64::decode(section["data"].as_str().unwrap()).unwrap();
    assert_eq!(section["shown_bytes"].as_u64().unwrap(), bytes.len() as u64);
    bytes
}

#[test]
fn actual_cli_retains_reviewable_git_output_after_capture_process_exit() {
    let fixture = Fixture::new();
    let before = fixture.parent_state();
    assert!(!fixture.marker.exists());
    let captured = success(fixture.capture());
    assert_eq!(captured["kind"], "child_output_capture");
    assert_eq!(captured["receipt"]["id"], OUTPUT_ID);
    assert_eq!(fs::read(&fixture.marker).unwrap(), b"validated");
    assert_eq!(fixture.parent_state(), before, "capture cannot integrate or commit");
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), CHANGED);

    let reviewed = success(fixture.review("65536"));
    assert_eq!(reviewed["kind"], "child_output_review");
    assert_eq!(reviewed["receipt"], captured["receipt"]);
    assert_eq!(reviewed["base"], fixture.base);
    assert_eq!(reviewed["source_revision"], fixture.base);
    assert_eq!(reviewed["truncated"], false);
    let patch = section_bytes(&reviewed["patch"]);
    assert_eq!(reviewed["patch"]["total_bytes"].as_u64().unwrap(), patch.len() as u64);
    assert_eq!(reviewed["patch"]["truncated"], false);
    assert!(String::from_utf8_lossy(&patch).contains("+retained CLI child output"));
    assert!(String::from_utf8_lossy(&patch).contains("GIT binary patch"));
    assert_eq!(reviewed["receipt"]["patch_digest"], ContentHash::of(&patch).to_string());
    let evidence = reviewed["receipt"]["evidence_digest"].as_str().unwrap();
    assert!(
        ContentHash::parse(evidence).is_some(),
        "full retained record has an exact digest"
    );
    assert_eq!(reviewed["validation"]["policy"], VALIDATION_POLICY);
    assert_eq!(reviewed["validation"]["status"]["code"], 0);
    assert_eq!(section_bytes(&reviewed["validation"]["stdout"]), b"actual-validation");
    assert!(section_bytes(&reviewed["validation"]["stderr"]).is_empty());
    assert!(reviewed["validation"].get("args").is_none());
    assert!(reviewed["validation"].get("environment").is_none());
    assert_eq!(fixture.parent_state(), before, "review is read-only");
    assert_eq!(
        fs::metadata(&fixture.registry).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let limited = success(fixture.review("32"));
    assert_eq!(
        limited["receipt"], reviewed["receipt"],
        "bounded display retains the full evidence identity"
    );
    assert_eq!(limited["truncated"], true);
    assert_eq!(limited["patch"]["truncated"], true);
    let prefix = section_bytes(&limited["patch"]);
    assert!(!prefix.is_empty() && prefix.len() <= 32);
    assert_eq!(prefix, patch[..prefix.len()]);
    let displayed = prefix.len()
        + section_bytes(&limited["validation"]["stdout"]).len()
        + section_bytes(&limited["validation"]["stderr"]).len();
    assert!(displayed <= 32, "max-bytes bounds combined displayed source content");
    assert_eq!(fixture.parent_state(), before);
}

use futures_executor::block_on;
use futures_util::{FutureExt as _, StreamExt as _};
use trogonai_harness_host::terminal_session::{
    TerminalEvent, TerminalEvents, TerminalHandle, TerminalLaunch, TerminalSessions, TerminalSize,
};
use trogonai_harness_host_native::terminal_session::NativeTerminalSessions;

struct OperatorPty {
    handle: Box<dyn TerminalHandle>,
    events: TerminalEvents,
    output: Vec<u8>,
    ended: Option<trogonai_harness_host::ExitStatus>,
}

impl OperatorPty {
    fn apply(fixture: &Fixture) -> Self {
        let mut environment = std::collections::BTreeMap::new();
        for (key, value) in [
            ("HOME", text(&fixture.root)),
            ("TROGONAI_AGENT_HOME", text(&fixture.profile)),
            ("PATH", "/usr/bin:/bin"),
            ("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1"),
            ("TROGONAI_AGENT_AUTO_UPGRADE", "0"),
            ("TROGONAI_AGENT_PERMISSION_MODE", "auto"),
        ] {
            environment.insert(key.to_owned(), value.to_owned());
        }
        environment.extend(coverage_profile());
        let command = trogonai_harness_host::Command::new(agent_binary::path())
            .arg("child-output")
            .arg("apply")
            .arg("--registry")
            .arg(text(&fixture.registry))
            .arg("--id")
            .arg(OUTPUT_ID)
            .arg("--parent")
            .arg(text(&fixture.parent))
            .current_dir(&fixture.parent)
            .with_only(environment);
        let mut handle =
            block_on(NativeTerminalSessions::new().open(TerminalLaunch::bare(command, TerminalSize::new(40, 120))))
                .expect("actual shipped CLI starts with real PTY stdin and stdout");
        let events = handle.events().unwrap();
        Self {
            handle,
            events,
            output: Vec::new(),
            ended: None,
        }
    }

    fn pump(&mut self) {
        while let Some(event) = self.events.next().now_or_never() {
            match event {
                Some(Ok(TerminalEvent::Output(bytes))) => {
                    assert!(self.output.len() + bytes.len() <= 2 * 1024 * 1024);
                    self.output.extend(bytes);
                }
                Some(Ok(TerminalEvent::Ended(status))) => {
                    self.ended = Some(status);
                    return;
                }
                Some(Ok(_)) => (),
                Some(Err(error)) => panic!("public CLI PTY failed: {error}"),
                None => {
                    assert!(self.ended.is_some(), "real CLI PTY closed before its status");
                    return;
                }
            }
        }
    }

    fn reviewed_prompt(&mut self, evidence_digest: &str) {
        let prompt = format!("Type apply {OUTPUT_ID} {evidence_digest} to apply:");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump();
            if self.output.windows(prompt.len()).any(|part| part == prompt.as_bytes()) {
                break;
            }
            assert!(
                self.ended.is_none(),
                "CLI exited before its actual review prompt: {:?}",
                String::from_utf8_lossy(&self.output)
            );
            assert!(
                Instant::now() < deadline,
                "CLI did not produce its bounded review prompt"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let rendered = String::from_utf8_lossy(&self.output);
        assert!(rendered.contains("retained CLI child output"));
        assert!(rendered.contains("actual-validation"));
        assert!(rendered.contains(evidence_digest));
        assert!(
            self.ended.is_none(),
            "Auto mode must wait for fresh terminal resolution"
        );
    }

    fn answer(&self, answer: &str) {
        block_on(self.handle.write(answer.as_bytes())).expect("operator answers after actual review");
    }

    fn finish(&mut self) -> trogonai_harness_host::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            self.pump();
            if let Some(status) = self.ended {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "actual CLI did not finish after operator resolution"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for OperatorPty {
    fn drop(&mut self) {
        block_on(self.handle.close(Duration::from_millis(200)));
    }
}

#[test]
fn actual_cli_apply_requires_fresh_terminal_confirmation_even_in_auto_mode() {
    let fixture = Fixture::new();
    let captured = success(fixture.capture());
    let before = fixture.parent_state();
    let evidence = captured["receipt"]["evidence_digest"].as_str().unwrap();
    for extra in [
        Vec::new(),
        vec!["--yes"],
        vec!["--approved", "true"],
        vec!["--evidence-digest", evidence],
    ] {
        let mut args = vec![
            "child-output",
            "apply",
            "--registry",
            text(&fixture.registry),
            "--id",
            OUTPUT_ID,
            "--parent",
            text(&fixture.parent),
        ];
        args.extend(extra);
        let mut command = fixture.command(&args);
        command.env("TROGONAI_AGENT_PERMISSION_MODE", "auto");
        let refused = bounded(command);
        assert!(
            !refused.status.success(),
            "nonterminal or argument-based approval must refuse"
        );
        assert_eq!(fixture.parent_state(), before);
    }

    let mut wrong = OperatorPty::apply(&fixture);
    wrong.reviewed_prompt(evidence);
    assert_eq!(fixture.parent_state(), before, "displaying review cannot apply");
    wrong.answer(&format!("apply {OUTPUT_ID} {}\n", "0".repeat(64)));
    assert_ne!(wrong.finish(), trogonai_harness_host::ExitStatus::Code(0));
    assert_eq!(fixture.parent_state(), before, "wrong full digest cannot integrate");
    drop(wrong);

    let mut approved = OperatorPty::apply(&fixture);
    approved.reviewed_prompt(evidence);
    assert_eq!(fixture.parent_state(), before);
    approved.answer(&format!("apply {OUTPUT_ID} {evidence}\n"));
    assert_eq!(approved.finish(), trogonai_harness_host::ExitStatus::Code(0));
    let after = fixture.parent_state();
    assert_eq!(after.0, before.0, "apply preserves parent HEAD");
    assert_eq!(after.1, before.1, "apply preserves index bytes");
    assert_eq!(after.2, before.2, "apply preserves refs");
    assert_eq!(after.4, CHANGED);
    assert_eq!(after.5, b"\0child\xfe");
    assert_eq!(fs::read(fixture.child.join("shared.txt")).unwrap(), CHANGED);
    assert_eq!(success(fixture.review("65536"))["receipt"], captured["receipt"]);
}

#[test]
fn actual_cli_refuses_a_parent_change_after_review_without_rollback() {
    let fixture = Fixture::new();
    let captured = success(fixture.capture());
    let evidence = captured["receipt"]["evidence_digest"].as_str().unwrap();
    let mut applying = OperatorPty::apply(&fixture);
    applying.reviewed_prompt(evidence);
    fs::write(fixture.parent.join("shared.txt"), b"operator edit after review\n").unwrap();
    let changed = fixture.parent_state();
    applying.answer(&format!("apply {OUTPUT_ID} {evidence}\n"));
    assert_ne!(applying.finish(), trogonai_harness_host::ExitStatus::Code(0));
    assert_eq!(
        fixture.parent_state(),
        changed,
        "stale approval cannot overwrite or roll back operator changes"
    );
    assert_eq!(success(fixture.review("65536"))["receipt"], captured["receipt"]);
}

#[test]
fn actual_cli_terminal_review_escapes_patch_controls_before_fresh_confirmation() {
    let fixture = Fixture::new();
    let untrusted = b"before\x1b]52;c;Y2xpcGJvYXJk\x07after\n";
    fs::write(fixture.child.join("shared.txt"), untrusted).unwrap();
    let captured = success(fixture.capture());
    let evidence = captured["receipt"]["evidence_digest"].as_str().unwrap();
    let reviewed = success(fixture.review("65536"));
    let patch = section_bytes(&reviewed["patch"]);
    assert!(patch.windows(5).any(|bytes| bytes == b"\x1b]52;"));
    let before = fixture.parent_state();
    let mut applying = OperatorPty::apply(&fixture);
    let prompt = format!("Type apply {OUTPUT_ID} {evidence} to apply:");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        applying.pump();
        if applying
            .output
            .windows(prompt.len())
            .any(|bytes| bytes == prompt.as_bytes())
        {
            break;
        }
        assert!(applying.ended.is_none(), "operator review ended before its real prompt");
        assert!(Instant::now() < deadline, "operator review never completed");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !applying.output.windows(5).any(|bytes| bytes == b"\x1b]52;"),
        "source content cannot execute a terminal control sequence"
    );
    let rendered = String::from_utf8_lossy(&applying.output);
    assert!(
        rendered.contains("\\x1b]52;c;Y2xpcGJvYXJk\\x07"),
        "escaped byte representation remains reviewable"
    );
    assert_eq!(fixture.parent_state(), before);
    applying.answer("decline\n");
    assert_ne!(applying.finish(), trogonai_harness_host::ExitStatus::Code(0));
    assert_eq!(fixture.parent_state(), before);
}

#[test]
fn actual_cli_text_review_preserves_diff_lines_without_emitting_source_controls() {
    let fixture = Fixture::new();
    let untrusted = b"before\x1b]52;c;Y2xpcGJvYXJk\x07after\r\tindent\n";
    fs::write(fixture.child.join("shared.txt"), untrusted).unwrap();
    success(fixture.capture());
    let reviewed = bounded(fixture.command(&[
        "child-output",
        "review",
        "--registry",
        text(&fixture.registry),
        "--id",
        OUTPUT_ID,
        "--max-bytes",
        "65536",
    ]));
    assert!(reviewed.status.success(), "actual CLI text review failed: {reviewed:?}");
    assert!(
        !reviewed
            .stdout
            .iter()
            .any(|byte| matches!(byte, 0x1b | 7 | b'\r' | b'\t')),
        "source controls must remain escaped even when line feeds are rendered"
    );
    let rendered = String::from_utf8(reviewed.stdout).unwrap();
    assert!(
        rendered.contains("\n+before\\x1b]52;c;Y2xpcGJvYXJk\\x07after\\r\\tindent\n"),
        "text review must preserve real diff line boundaries and escape non-line-feed controls"
    );
}
