//! Saved inputs retain manual review without blocking valid native work.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};
use std::time::{Duration, Instant};
#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance::{Profile, Provider, Reply};
use terminal_acceptance_tests as terminal_acceptance;

fn committed(profile: &Profile, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while profile.committed_turn_count() < count {
        assert!(Instant::now() < deadline, "turn was not durably committed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn an_unavailable_saved_skill_is_retained_without_starving_work_across_reopens() {
    const TEST: &str = "an_unavailable_saved_skill_is_retained_without_starving_work_across_reopens";
    const POISON: &str = "missing task";
    const VALID: &str = "Complete the valid saved sibling.";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("QUEUE_SEED"),
        Reply::Text("QUEUE_VALID_COMPLETED"),
        Reply::Text("QUEUE_REOPEN_ONE"),
        Reply::Text("QUEUE_REOPEN_TWO"),
    ]);
    let profile = Profile::new("saved-skill-native-recovery", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], Duration::from_secs(40));
    first.submit("Seed a real native session.");
    first.until("QUEUE_SEED");
    committed(&profile, 1);
    let session = profile.only_session_id();
    first.finish();
    let path = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(&session)
        .join("turn-queue/turns.json");
    let skill = json!({"start":0,"end":7,"name":"missing",
        "path":profile.workspace().join("uninstalled/SKILL.md"),"owns_trailing_separator":false});
    let poison = json!({"id":1,"phase":"pending","kind":"prompt",
        "input":trogonai_harness_types::UserTurn::new(POISON),"skills":[skill]});
    let valid = json!({"id":2,"phase":"pending","kind":"prompt",
        "input":trogonai_harness_types::UserTurn::new(VALID),"skills":[]});
    std::fs::write(
        &path,
        json!({"version":1,"next_id":3,"records":[poison.clone(),valid]}).to_string(),
    )
    .unwrap();
    for (index, answer) in ["QUEUE_REOPEN_ONE", "QUEUE_REOPEN_TWO"].iter().enumerate() {
        let resumed = pty_harness::AcceptancePty::start_with_watchdog(
            TEST,
            &profile,
            &["resume", "--id", &session],
            &[],
            Duration::from_secs(40),
        );
        if !String::from_utf8_lossy(&resumed.startup).contains("QUEUE_SEED") {
            resumed.until("QUEUE_SEED");
        }
        resumed.submit("/queue resume");
        if index == 0 {
            resumed.until("QUEUE_VALID_COMPLETED");
            committed(&profile, 2);
            assert!(serde_json::to_string(&provider.request(1)).unwrap().contains(VALID));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let records: Value = loop {
            let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            if saved["records"].as_array().unwrap().len() == 1 {
                break saved;
            }
            assert!(
                Instant::now() < deadline,
                "committed sibling was not acknowledged: {saved}"
            );
            pty_harness::read_master_for(&resumed.master, Duration::from_millis(20));
        };
        assert_eq!(records["records"].as_array().unwrap().len(), 1);
        assert_eq!(records["records"][0]["phase"], "interrupted");
        assert_eq!(records["records"][0]["input"], poison["input"]);
        assert_eq!(records["records"][0]["skills"], poison["skills"]);
        resumed.submit("Continue ordinary work after queue review.");
        resumed.until(answer);
        committed(&profile, index + 3);
        resumed.finish();
    }
    assert_eq!(provider.request_count(), 4);
    for index in 1..4 {
        assert!(
            !serde_json::to_string(&provider.request(index))
                .unwrap()
                .contains(POISON)
        );
    }
    terminal_acceptance::persist_requests(&profile, &provider);
}
