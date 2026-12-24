//! Accepted native turns survive a process restart without replaying running work.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::{Duration, Instant};

use serde_json::Value;

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
#[path = "../../trogonai-harness-cli/tests/support/turn_guidance.rs"]
mod turn_guidance;
use terminal_acceptance::{Profile, Provider, Reply};
use terminal_acceptance_tests as terminal_acceptance;

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn accepted_native_queue_survives_a_crash_and_requires_explicit_resume() {
    const TEST: &str = "accepted_native_queue_survives_a_crash_and_requires_explicit_resume";
    const QUEUED: &str = "DURABLE_PENDING_REQUEST";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("DURABLE_SEED_DONE"),
        Reply::HeldText("DURABLE_RUNNING_HELD"),
        Reply::Text("DURABLE_PENDING_DONE"),
        Reply::Text("DURABLE_NEW_DONE"),
    ]);
    let profile = Profile::new("durable-turn-queue", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let trace = profile.home().join("queue-trace.internal.trogonai.md");
    let first = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["tui"],
        &[
            ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().expect("trace path")),
            ("TROGONAI_AGENT_TRACE_SCOPES", "input,worker"),
        ],
        Duration::from_secs(30),
    );
    first.submit("Save a completed turn before queueing.");
    first.until("DURABLE_SEED_DONE");
    let deadline = Instant::now() + Duration::from_secs(5);
    while profile.committed_turn_count() != 1 {
        assert!(Instant::now() < deadline, "seed was not saved");
        pty_harness::read_master_for(&first.master, Duration::from_millis(20));
    }
    let session = profile.only_session_id();
    first.submit("DURABLE_INTERRUPTED_REQUEST");
    first.until("DURABLE_RUNNING_HELD");
    first.submit(QUEUED);
    let queued_trace = format!("queued prompt bytes={}", QUEUED.len());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(&trace)
        .unwrap_or_default()
        .contains(&queued_trace)
    {
        assert!(Instant::now() < deadline, "second request was not accepted");
        pty_harness::read_master_for(&first.master, Duration::from_millis(20));
    }
    assert_eq!(provider.request_count(), 2);
    first.crash();
    provider.finish_held_request(2);

    let resumed = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        Duration::from_secs(30),
    );
    resumed.submit("/queue");
    let mut screen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !String::from_utf8_lossy(&screen).contains(QUEUED) {
        assert!(
            Instant::now() < deadline,
            "accepted queued turn was lost after restart: {}",
            String::from_utf8_lossy(&screen)
        );
        screen.extend(pty_harness::read_master_for(&resumed.master, Duration::from_millis(20)));
    }
    assert!(String::from_utf8_lossy(&screen).contains("interrupted"));
    assert_eq!(provider.request_count(), 2, "restoration is not permission to run");
    resumed.submit("/queue resume");
    resumed.until("DURABLE_PENDING_DONE");
    let request = provider.request(2);
    let messages = request["messages"].as_array().expect("messages");
    assert!(
        messages
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == turn_guidance::guided(QUEUED))
    );
    // The crash cut the running turn off; the queued prompt gives up continuing
    // it, not the turn itself, so the interrupted request stays in the history
    // the queued prompt is answered with, ahead of it.
    let position = |content: &str| {
        messages
            .iter()
            .position(|m| m["role"] == "user" && m["content"] == turn_guidance::guided(content))
    };
    let interrupted =
        position("DURABLE_INTERRUPTED_REQUEST").expect("the turn the crash interrupted stays in the history");
    assert!(interrupted < position(QUEUED).expect("the queued prompt is sent"));
    resumed.submit("Finish a fresh request after the recovered queue.");
    resumed.until("DURABLE_NEW_DONE");
    let queue_file = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(&session)
        .join("turn-queue/turns.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let document: Value =
            serde_json::from_slice(&std::fs::read(&queue_file).expect("the session owns its queue")).unwrap();
        let records = document["records"].as_array().unwrap();
        if records.len() == 1 && records[0]["phase"] == "interrupted" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "completed intents were not acknowledged: {document}"
        );
        pty_harness::read_master_for(&resumed.master, Duration::from_millis(20));
    }
    resumed.submit("/queue discard");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let document: Value = serde_json::from_slice(&std::fs::read(&queue_file).unwrap()).unwrap();
        if document["records"].as_array().unwrap().is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "discard did not reach durable storage");
        pty_harness::read_master_for(&resumed.master, Duration::from_millis(20));
    }
    resumed.submit("/queue resume");
    resumed.submit("/queue");
    resumed.until("Saved turn queue");
    resumed.finish();
    assert_eq!(provider.request_count(), 4);
    assert_eq!(profile.only_session_id(), session);
    let requests: Vec<Value> = provider.requests();
    assert!(
        requests[3]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["content"] == "DURABLE_PENDING_DONE")
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_fresh_session_never_executes_the_previous_sessions_pending_input() {
    const TEST: &str = "a_fresh_session_never_executes_the_previous_sessions_pending_input";
    const QUEUED: &str = "OLD_SESSION_PENDING_MUST_NOT_RUN";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("QUEUE_BOUNDARY_SEED"),
        Reply::PendingStream("QUEUE_BOUNDARY_BUSY"),
        Reply::Text("QUEUE_BOUNDARY_NEW_DONE"),
    ]);
    let profile = Profile::new("durable-queue-new", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let trace = profile.home().join("boundary-trace.internal.trogonai.md");
    let trogonai = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["tui"],
        &[
            ("TROGONAI_AGENT_TRACE_LOG", trace.to_str().unwrap()),
            ("TROGONAI_AGENT_TRACE_SCOPES", "input,worker"),
        ],
        Duration::from_secs(30),
    );
    trogonai.submit("Complete the old session seed.");
    trogonai.until("QUEUE_BOUNDARY_SEED");
    let deadline = Instant::now() + Duration::from_secs(5);
    while profile.committed_turn_count() != 1 {
        assert!(Instant::now() < deadline);
        pty_harness::read_master_for(&trogonai.master, Duration::from_millis(20));
    }
    let old = profile.only_session_id();
    trogonai.submit("Hold this old-session request open.");
    trogonai.until("QUEUE_BOUNDARY_BUSY");
    trogonai.submit(QUEUED);
    let accepted = format!("queued prompt bytes={}", QUEUED.len());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(&trace).unwrap_or_default().contains(&accepted) {
        assert!(Instant::now() < deadline, "the pending old input was not accepted");
        pty_harness::read_master_for(&trogonai.master, Duration::from_millis(20));
    }
    trogonai.submit("/new");
    let deadline = Instant::now() + Duration::from_secs(6);
    while std::fs::read_dir(profile.home().join(".trogonai-agent/sessions"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("session.json").is_file())
        .count()
        != 2
    {
        assert!(
            Instant::now() < deadline,
            "the fresh session did not acquire its own durable identity"
        );
        pty_harness::read_master_for(&trogonai.master, Duration::from_millis(20));
    }
    trogonai.submit("Answer only the new session request.");
    trogonai.until("QUEUE_BOUNDARY_NEW_DONE");
    trogonai.finish();
    assert_eq!(provider.request_count(), 3);
    let request = provider.request(2);
    assert!(
        !request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["content"].as_str().is_some_and(|text| text.contains(QUEUED)))
    );
    let old_queue: Value = serde_json::from_slice(
        &std::fs::read(
            profile
                .home()
                .join(".trogonai-agent/sessions")
                .join(old)
                .join("turn-queue/turns.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        !old_queue["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|record| record["input"]["text"] == QUEUED),
        "new-session cancellation must durably delete the queued draft"
    );
}
