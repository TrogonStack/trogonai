//! A native process crash cannot leave an unanswered call in later requests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance::{Profile, Provider, Reply};
use terminal_acceptance_tests as terminal_acceptance;

struct OwnedCommand(u32);

impl Drop for OwnedCommand {
    fn drop(&mut self) {
        pty_harness::kill_process(self.0);
    }
}

fn wait_for_committed_turns(profile: &terminal_acceptance::Profile, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while profile.committed_turn_count() < count {
        assert!(Instant::now() < deadline, "the native turn was not committed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn assert_paired_calls(request: &Value) {
    let mut pending = BTreeSet::new();
    for message in request["messages"].as_array().expect("provider messages") {
        if message["role"] == "tool" {
            let id = message["tool_call_id"].as_str().expect("result call identity");
            assert!(pending.remove(id), "orphan result {id}: {request}");
        } else {
            assert!(pending.is_empty(), "unanswered calls: {pending:?}: {request}");
            if let Some(calls) = message["tool_calls"].as_array() {
                for call in calls {
                    let id = call["id"].as_str().expect("tool call identity");
                    assert!(pending.insert(id), "duplicate pending call {id}");
                }
            }
        }
    }
    assert!(pending.is_empty(), "request ends with unanswered calls: {request}");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_crash_during_a_tool_call_does_not_poison_fresh_native_resume_or_replay_effects() {
    const TEST: &str = "a_crash_during_a_tool_call_does_not_poison_fresh_native_resume_or_replay_effects";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("CRASH_RECOVERY_SEED"),
        Reply::Tool {
            id: "crash-effect",
            name: "shell_session",
            arguments: json!({
                "action": "run",
                "profile": "clean",
                "yield_time_ms": 30000,
                "command": "printf 'effect\\n' >> crash-effects; printf '%s\\n' \"$$\" > crash-tool.pid; exec sleep 300",
            }),
        },
        Reply::Text("FIRST_POST_CRASH_DONE"),
        Reply::Text("SECOND_POST_CRASH_DONE"),
    ]);
    let profile = Profile::new("crash-tool-resume", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value =
        serde_json::from_slice(&std::fs::read(&settings_path).expect("settings")).expect("settings JSON");
    settings["permission_mode"] = json!("yolo");
    std::fs::write(settings_path, settings.to_string()).expect("fixture permissions");

    let first = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], Duration::from_secs(30));
    first.submit("Remember the completed conversation before the crash.");
    first.until("CRASH_RECOVERY_SEED");
    wait_for_committed_turns(&profile, 1);
    let session = profile.only_session_id();
    first.submit("Start the fixture command and wait for it.");
    let pid_path = profile.workspace().join("crash-tool.pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    let shell_pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_path)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
        {
            break pid;
        }
        output.extend(pty_harness::read_master_for(&first.master, Duration::from_millis(20)));
        assert!(
            Instant::now() < deadline,
            "tool did not start: {}",
            String::from_utf8_lossy(&output)
        );
    };
    let _command = OwnedCommand(shell_pid);
    let effects = profile.workspace().join("crash-effects");
    assert_eq!(std::fs::read_to_string(&effects).expect("effect"), "effect\n");
    assert_eq!(provider.requests().len(), 2, "tool has not returned a result");
    first.crash();

    let resumed = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        Duration::from_secs(30),
    );
    assert_eq!(provider.requests().len(), 2, "resume must not replay the tool");
    resumed.submit("Continue with a new request after the crash.");
    resumed.until("FIRST_POST_CRASH_DONE");
    wait_for_committed_turns(&profile, 2);
    resumed.submit("Complete another request in this same session.");
    resumed.until("SECOND_POST_CRASH_DONE");
    wait_for_committed_turns(&profile, 3);
    resumed.finish();

    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests[2..] {
        assert_paired_calls(request);
        assert!(
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| { message["role"] == "assistant" && message["content"] == "CRASH_RECOVERY_SEED" })
        );
    }
    assert!(
        requests[3]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| { message["role"] == "assistant" && message["content"] == "FIRST_POST_CRASH_DONE" })
    );
    assert_eq!(profile.only_session_id(), session);
    assert_eq!(std::fs::read_to_string(effects).expect("effect history"), "effect\n");
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[allow(dead_code)]
#[path = "../../trogonai-harness-cli/tests/support/prompt_vt.rs"]
mod prompt_vt_tests;
use prompt_vt_tests as prompt_vt;

fn collect_hint_output(
    terminal: &mut prompt_vt::TerminalHistory,
    pty: &pty_harness::AcceptancePty,
    profile: &terminal_acceptance::Profile,
    needle: &str,
) {
    let bytes = pty_harness::read_master_until(&pty.master, Duration::from_secs(5), |bytes| {
        let mut view = prompt_vt::TerminalHistory::new(24, 80);
        view.feed(bytes);
        view.rows().join("\n").contains(needle)
    });
    terminal.feed(&bytes);
    terminal.retain(profile.home());
    assert!(
        terminal.rows().join("\n").contains(needle),
        "missing {needle:?}: {} stderr={}",
        terminal.rows().join("\n"),
        pty.shepherd.stderr_buffer.lock().unwrap()
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn plain_launch_points_at_the_crashed_session_without_resending_it() {
    const TEST: &str = "plain_launch_points_at_the_crashed_session_without_resending_it";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![Reply::HeldText("HINT_CRASH_HELD")]);
    let profile = Profile::new("plain-interrupted-hint", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    first.submit("Hold this request until the crash.");
    first.until("HINT_CRASH_HELD");
    assert_eq!(provider.request_count(), 1);
    assert!(
        profile.recovery_checkpoint().is_some(),
        "provider admission must be durable before the crash"
    );
    let session = profile.only_session_id();
    first.crash();
    let prior_log = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(&session)
        .join("events.jsonl");
    let before = std::fs::read(&prior_log).expect("crashed session journal");

    let plain = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    let mut terminal = prompt_vt::TerminalHistory::new(24, 80);
    terminal.feed(&plain.startup);
    terminal.retain(profile.home());
    let command = format!("trogonai-agent resume --id {session}");
    if !terminal.rows().join("\n").contains(&command) {
        collect_hint_output(&mut terminal, &plain, &profile, &command);
    }
    assert!(terminal.rows().join("\n").contains("Interrupted turn"));
    // An unsubmitted draft is a positive input/render barrier without a model turn.
    pty_harness::write_master(&plain.master, b"HINT_INPUT_RESPONSIVE");
    collect_hint_output(&mut terminal, &plain, &profile, "HINT_INPUT_RESPONSIVE");
    terminal.assert_once_in_order(&["Interrupted turn"]);
    assert!(
        !terminal.rows().join("\n").contains("HINT_CRASH_HELD"),
        "plain launch starts a fresh transcript"
    );
    plain.finish();
    assert_eq!(
        provider.request_count(),
        1,
        "plain launch must not resend the held request"
    );
    assert_eq!(
        std::fs::read(prior_log).expect("prior journal"),
        before,
        "observation must not recover or append to the prior session"
    );
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn plain_launch_does_not_call_a_completed_session_interrupted() {
    const TEST: &str = "plain_launch_does_not_call_a_completed_session_interrupted";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![Reply::Text("HINT_CLEAN_DONE")]);
    let profile = Profile::new("plain-clean-hint", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    first.submit("Finish this turn.");
    first.until("HINT_CLEAN_DONE");
    wait_for_committed_turns(&profile, 1);
    first.finish();
    let plain = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    let mut terminal = prompt_vt::TerminalHistory::new(24, 80);
    terminal.feed(&plain.startup);
    pty_harness::write_master(&plain.master, b"HINT_CLEAN_INPUT");
    collect_hint_output(&mut terminal, &plain, &profile, "HINT_CLEAN_INPUT");
    assert!(!terminal.rows().join("\n").contains("Interrupted turn"));
    plain.finish();
    assert_eq!(provider.request_count(), 1);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn plain_launch_after_a_real_tool_crash_only_offers_guidance() {
    const TEST: &str = "plain_launch_after_a_real_tool_crash_only_offers_guidance";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![Reply::Tool {
        id: "hint-effect",
        name: "shell_session",
        arguments: json!({
            "action": "run", "profile": "clean", "yield_time_ms": 30000,
            "command": "printf 'effect\\n' >> hint-effects; printf '%s\\n' \"$$\" > hint-tool.pid; exec sleep 300",
        }),
    }]);
    let profile = Profile::new("plain-tool-hint", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let settings_path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["permission_mode"] = json!("yolo");
    std::fs::write(settings_path, settings.to_string()).unwrap();
    let first = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    first.submit("Start the fixture command and wait for it.");
    let pid_path = profile.workspace().join("hint-tool.pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
        {
            break pid;
        }
        output.extend(pty_harness::read_master_for(&first.master, Duration::from_millis(20)));
        assert!(
            Instant::now() < deadline,
            "tool did not start: {}",
            String::from_utf8_lossy(&output)
        );
    };
    let _command = OwnedCommand(pid);
    let effects = profile.workspace().join("hint-effects");
    assert_eq!(std::fs::read(&effects).unwrap(), b"effect\n");
    assert_eq!(provider.request_count(), 1);
    assert!(profile.recovery_checkpoint().is_some());
    let session = profile.only_session_id();
    first.crash();
    let prior_log = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(&session)
        .join("events.jsonl");
    let before = std::fs::read(&prior_log).unwrap();
    let plain = pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
    let mut terminal = prompt_vt::TerminalHistory::new(24, 80);
    terminal.feed(&plain.startup);
    let command = format!("trogonai-agent resume --id {session}");
    if !terminal.rows().join("\n").contains(&command) {
        collect_hint_output(&mut terminal, &plain, &profile, &command);
    }
    plain.finish();
    assert_eq!(provider.request_count(), 1);
    assert_eq!(std::fs::read(effects).unwrap(), b"effect\n");
    assert_eq!(std::fs::read(prior_log).unwrap(), before);
}
