//! Interrupted approvals cannot keep a freshly resumed native turn blocked.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::{Duration, Instant};

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

use pty_harness::{AcceptancePty, read_master_for, tool_result, write_master};
use std::io::Read as _;
use terminal_acceptance::{Profile, Provider, Reply};

#[test]
fn a_managed_child_without_answer_delivery_cannot_gain_authority_on_reopen() {
    const TEST: &str = "a_managed_child_without_answer_delivery_cannot_gain_authority_on_reopen";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("MANAGED_SEED"),
        Reply::Tool {
            id: "delegate-ask",
            name: "subagent",
            arguments: serde_json::json!({"request":{"action":"run", "task":"Run the fixture shell command."}}),
        },
        Reply::Shell {
            id: "child-ask",
            command: "printf 'unexpected\\n' >> managed-approval.executions",
        },
        Reply::Text("CHILD_ASK_REFUSED"),
        Reply::Text("PARENT_ASK_REFUSED"),
        Reply::Text("REOPEN_WITHOUT_CHILD_AUTHORITY"),
    ]);
    let profile = Profile::new("managed-approval-boundary", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let effect = profile.workspace().join("managed-approval.executions");
    let first = AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], Duration::from_secs(30));
    first.submit("Save the root session.");
    first.until("MANAGED_SEED");
    let session = profile.only_session_id();
    let session_id = trogonai_harness_types::SessionId::new(&session).unwrap();
    let session_root = profile.home().join(".trogonai-agent/sessions").join(&session);
    let directory = trogonai_harness_host_native::open_private_dir(&session_root).unwrap();
    let load_seed = || {
        assert!(std::fs::metadata(session_root.join("events.jsonl")).unwrap().len() <= 1024 * 1024);
        futures_executor::block_on(trogonai_harness_session::migration::load_schema_v3_read_only(
            directory.as_ref(),
            &session_id,
        ))
    };
    let has_seed = |import: &trogonai_harness_session::migration::SchemaV3Import| {
        import.state.history.turns().iter().any(|turn| {
            turn.user().is_some_and(|user| user.text == "Save the root session.")
                && turn.assistant_text() == Some("MANAGED_SEED")
        })
    };
    let seed_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if profile.committed_turn_count() >= 1 && load_seed().as_ref().is_ok_and(has_seed) {
            break;
        }
        assert!(
            Instant::now() < seed_deadline,
            "the exact seed must be in the authoritative committed prefix before crash"
        );
        read_master_for(&first.master, Duration::from_millis(20));
    }
    assert!(Instant::now() < seed_deadline);
    first.crash();
    let after_crash_started = Instant::now();
    let after_crash = load_seed().expect("the committed seed remains readable after crash");
    assert!(
        has_seed(&after_crash),
        "the exact seed must remain in the authoritative committed prefix after crash"
    );
    assert!(after_crash_started.elapsed() < Duration::from_secs(5));
    let started = Instant::now();
    let deadline = started + Duration::from_secs(5);
    let stdout_path = profile.home().join("headless-delegation-stdout.internal.trogonai.md");
    let stderr_path = profile.home().join("headless-delegation-stderr.internal.trogonai.md");
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
        command.args(["-p", &terminal_acceptance::sandbox_policy(profile.home())]);
        command.arg(env!("CARGO_BIN_EXE_trogonai-tui"));
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_trogonai-tui"));
    command
        .args([
            "ask",
            "--json",
            // `ask` offers `subagent` only on request, and this run delegates.
            "--tools",
            "+subagent",
            "--provider",
            "pty",
            "--model",
            "pty/model",
            "--resume-id",
            &session,
            "Delegate the fixture command to a child.",
        ])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("TERM", "dumb")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .stdin(std::process::Stdio::null())
        .stdout(std::fs::File::create(&stdout_path).unwrap())
        .stderr(std::fs::File::create(&stderr_path).unwrap());
    let mut child = command.spawn().expect("the actual saved headless ask starts");
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("the owned headless ask is waitable") {
            break exit;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the headless delegation must finish and be reaped within five seconds");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let read_output = |path: &std::path::Path| {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .unwrap()
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .unwrap();
        assert!(bytes.len() <= 1024 * 1024, "bounded headless output");
        bytes
    };
    let stdout = read_output(&stdout_path);
    let stderr = read_output(&stderr_path);
    assert!(exit.success(), "{}", String::from_utf8_lossy(&stderr));
    assert!(pty_harness::contains(&stdout, b"PARENT_ASK_REFUSED"));
    assert_eq!(provider.request_count(), 5);
    let refused = tool_result(&provider.request(3), "child-ask");
    let refused: serde_json::Value = serde_json::from_str(&refused).unwrap();
    assert_eq!(refused["error"]["type"], "tool_permission_denied");
    assert_eq!(refused["error"]["reason"], "permission_required");
    assert_eq!(refused["error"]["denied"], true);
    assert!(!effect.exists());
    let committed_root_count = || {
        let bytes = read_output(&session_root.join("events.jsonl"));
        let text = std::str::from_utf8(&bytes).unwrap();
        trogonai_harness_session::conversation_replay::load_conversation_archive_from_text(
            text,
            text.len() as u64,
            false,
        )
        .unwrap()
        .len()
    };
    assert_eq!(committed_root_count(), 2);
    assert!(started.elapsed() < Duration::from_secs(5));
    let resumed = AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        Duration::from_secs(30),
    );
    assert_eq!(provider.request_count(), 5);
    assert_eq!(committed_root_count(), 2);
    committed_root(&profile, &resumed, &session, 2);
    let reopened_events = std::fs::read_to_string(
        profile
            .home()
            .join(".trogonai-agent/sessions")
            .join(&session)
            .join("events.jsonl"),
    )
    .unwrap();
    let previous_commits = reopened_events
        .lines()
        .filter(|line| line.contains("\"turn_completed\"") || line.contains("\"kind\":\"history_turn_committed\""))
        .count();
    resumed.submit("Continue without delegating or executing anything.");
    resumed.until("REOPEN_WITHOUT_CHILD_AUTHORITY");
    committed_root(&profile, &resumed, &session, previous_commits + 1);
    resumed.finish();
    assert_eq!(provider.request_count(), 6);
    assert!(!effect.exists());
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
fn an_interactive_managed_child_is_refused_without_answer_delivery_on_reopen() {
    const TEST: &str = "an_interactive_managed_child_is_refused_without_answer_delivery_on_reopen";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("MANAGED_SEED"),
        Reply::Tool {
            id: "delegate-ask",
            name: "subagent",
            arguments: serde_json::json!({"request":{"action":"run", "task":"Run the fixture shell command."}}),
        },
        Reply::Shell {
            id: "child-ask",
            command: "printf 'unexpected\\n' >> managed-approval.executions",
        },
        Reply::Text("CHILD_ASK_REFUSED"),
        Reply::Text("PARENT_ASK_REFUSED"),
        Reply::Text("REOPEN_WITHOUT_CHILD_AUTHORITY"),
    ]);
    let profile = Profile::new("managed-child-no-answer", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let effect = profile.workspace().join("managed-approval.executions");
    let first = AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], Duration::from_secs(30));
    first.submit("Save the root session.");
    first.until("MANAGED_SEED");
    committed(&profile, &first, 1);
    let session = profile.only_session_id();
    first.submit("Delegate the fixture command to a child.");
    let refused_turn = first.until("PARENT_ASK_REFUSED");
    assert!(
        !pty_harness::contains(&refused_turn, b"3 deny  (Enter confirms"),
        "an unavailable child answer route must refuse without offering an approval"
    );
    committed_root(&profile, &first, &session, 2);
    assert_eq!(provider.request_count(), 5);
    let refused = tool_result(&provider.request(3), "child-ask");
    let refused: serde_json::Value = serde_json::from_str(&refused).unwrap();
    assert_eq!(refused["error"]["type"], "tool_permission_denied");
    assert_eq!(refused["error"]["reason"], "permission_required");
    assert_eq!(refused["error"]["denied"], true);
    assert!(!effect.exists());
    first.crash();
    let resumed = AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        Duration::from_secs(30),
    );
    assert_eq!(provider.request_count(), 5);
    let reopened_events = std::fs::read_to_string(
        profile
            .home()
            .join(".trogonai-agent/sessions")
            .join(&session)
            .join("events.jsonl"),
    )
    .unwrap();
    let previous_commits = reopened_events
        .lines()
        .filter(|line| line.contains("\"turn_completed\"") || line.contains("\"kind\":\"history_turn_committed\""))
        .count();
    resumed.submit("Continue without delegating or executing anything.");
    resumed.until("REOPEN_WITHOUT_CHILD_AUTHORITY");
    committed_root(&profile, &resumed, &session, previous_commits + 1);
    resumed.finish();
    assert_eq!(provider.request_count(), 6);
    assert!(!effect.exists());
    terminal_acceptance::persist_requests(&profile, &provider);
}

fn committed_root(profile: &Profile, terminal: &AcceptancePty, session: &str, count: usize) {
    let path = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(session)
        .join("events.jsonl");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let events = std::fs::read_to_string(&path).unwrap();
        let completed = events
            .lines()
            .filter(|line| line.contains("\"turn_completed\"") || line.contains("\"kind\":\"history_turn_committed\""))
            .count();
        if completed >= count {
            return;
        }
        assert!(Instant::now() < deadline, "the root turn must commit");
        read_master_for(&terminal.master, Duration::from_millis(20));
    }
}

fn committed(profile: &Profile, terminal: &AcceptancePty, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while profile.committed_turn_count() < count {
        assert!(Instant::now() < deadline, "the actual turn must commit");
        read_master_for(&terminal.master, Duration::from_millis(20));
    }
}

#[test]
fn a_fresh_resume_retires_an_interrupted_approval_and_accepts_each_new_answer_once() {
    const TEST: &str = "a_fresh_resume_retires_an_interrupted_approval_and_accepts_each_new_answer_once";
    const COMMAND: &str = "printf 'once\\n' >> approval-recovery.executions; printf 'APPROVAL_%s\\n' 'RECOVERY_EFFECT'";
    const QUESTION: &str = "Would you like to run the following command?";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("APPROVAL_RECOVERY_SEED"),
        Reply::Shell {
            id: "interrupted-approval",
            command: COMMAND,
        },
        Reply::Shell {
            id: "fresh-approval",
            command: COMMAND,
        },
        Reply::Text("APPROVAL_RECOVERY_FIRST_DONE"),
        Reply::Shell {
            id: "separate-approval",
            command: COMMAND,
        },
        Reply::Text("APPROVAL_RECOVERY_SECOND_DONE"),
    ]);
    let profile = Profile::new("native-approval-recovery", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let effect = profile.workspace().join("approval-recovery.executions");
    let first = AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], Duration::from_secs(30));
    first.submit("Save a turn before an interrupted approval.");
    first.until("APPROVAL_RECOVERY_SEED");
    committed(&profile, &first, 1);
    let session = profile.only_session_id();
    first.submit("Offer the fixture command and wait for my approval.");
    first.until(QUESTION);
    assert_eq!(provider.request_count(), 2);
    assert!(!effect.exists(), "the pending call has no effect before approval");
    first.crash();

    let resumed = AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        Duration::from_secs(30),
    );
    assert_eq!(
        provider.request_count(),
        2,
        "reopen is not approval or automatic replay"
    );
    assert!(!effect.exists());
    resumed.submit("Offer the fixture command in a fresh turn.");
    resumed.until(QUESTION);
    assert_eq!(provider.request_count(), 3);
    assert!(!effect.exists(), "the old pending question grants nothing");
    write_master(&resumed.master, b"1");
    resumed.until("APPROVAL_RECOVERY_FIRST_DONE");
    committed(&profile, &resumed, 2);
    assert!(tool_result(&provider.request(3), "fresh-approval").contains("APPROVAL_RECOVERY_EFFECT"));
    assert_eq!(std::fs::read_to_string(&effect).unwrap(), "once\n");

    resumed.submit("Offer the same command as a separate approval.");
    resumed.until(QUESTION);
    assert_eq!(provider.request_count(), 5);
    assert_eq!(
        std::fs::read_to_string(&effect).unwrap(),
        "once\n",
        "the first answer cannot grant the next call"
    );
    write_master(&resumed.master, b"1");
    resumed.until("APPROVAL_RECOVERY_SECOND_DONE");
    committed(&profile, &resumed, 3);
    assert!(tool_result(&provider.request(5), "separate-approval").contains("APPROVAL_RECOVERY_EFFECT"));
    resumed.finish();
    assert_eq!(provider.request_count(), 6);
    assert_eq!(profile.only_session_id(), session);
    assert_eq!(std::fs::read_to_string(&effect).unwrap(), "once\nonce\n");
    terminal_acceptance::persist_requests(&profile, &provider);
}
