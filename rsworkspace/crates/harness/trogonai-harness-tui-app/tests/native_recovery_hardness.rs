//! Large and rejected work cannot prevent a later native turn or fresh resume.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;

use terminal_acceptance::{Profile, Provider, Reply};
use trogonai_harness_session::conversation_event::{
    ConversationAssistant, ConversationEnvelope, ConversationEvent, ConversationTurnCompleted, ConversationUser,
    decode_conversation_envelope, encode_conversation_frame,
};
use trogonai_harness_session::conversation_frame::CONVERSATION_SCHEMA_VERSION;
use trogonai_harness_session::session_metadata::{SessionMetadata, decode_session_metadata, encode_session_metadata};
use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::{ModelId, ProviderId, SessionId, UnixMillis};

/// Waits, until the scenario's watchdog, for `count` turns to be durable.
fn committed(profile: &Profile, count: usize, terminal: &pty_harness::AcceptancePty) {
    terminal.wait_until("turn was not durably committed", || {
        profile.committed_turn_count() >= count
    });
}

fn queue(profile: &Profile) -> Value {
    queue_if_written(profile).expect("durable input queue")
}

/// The queue once the session has written it, for a poll that runs before then.
fn queue_if_written(profile: &Profile) -> Option<Value> {
    let path = profile
        .home()
        .join(".trogonai-agent/sessions")
        .join(profile.only_session_id())
        .join("turn-queue/turns.json");
    let bytes = std::fs::read(path).ok()?;
    Some(serde_json::from_slice(&bytes).unwrap())
}

fn full_access(profile: &Profile) {
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["permission_mode"] = json!("yolo");
    std::fs::write(path, settings.to_string()).unwrap();
}

/// Hang guard for each terminal of the 18 MiB scenario. Every step waits on
/// its own signal; rendering and replaying 18 MiB is CPU-bound, so on a
/// machine running many tests at once it needs a multiple of its idle ~10 s.
const LARGE_OUTPUT_WATCHDOG: Duration = pty_harness::HANG_GUARD;

/// Reads until `needle` appears, scanning only the new bytes each time so a
/// many-megabyte stream is not rescanned per read. Rendering 18 MiB is
/// CPU-bound, so this waits until the scenario's watchdog, not a fixed time.
fn until_large_output(terminal: &pty_harness::AcceptancePty, needle: &str) -> Vec<u8> {
    let scanned = std::cell::Cell::new(0usize);
    let found = std::cell::Cell::new(false);
    let bytes = pty_harness::read_master_until(&terminal.master, terminal.remaining(), |bytes| {
        let start = scanned.get().saturating_sub(needle.len());
        scanned.set(bytes.len());
        let matched = bytes[start..]
            .windows(needle.len())
            .any(|window| window == needle.as_bytes());
        found.set(matched);
        matched
    });
    assert!(
        found.get(),
        "large output never showed {needle:?}: {}",
        String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(4096)..])
    );
    bytes
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn an_eighteen_mebibyte_listing_cannot_poison_later_native_turns_or_resume() {
    const TEST: &str = "an_eighteen_mebibyte_listing_cannot_poison_later_native_turns_or_resume";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "large-listing",
            name: "shell_session",
            arguments: json!({
                "action":"run", "profile":"clean", "yield_time_ms":30000,
                "command":r#"python3 -c 'import os,pathlib
with pathlib.Path("listing-executions").open("a") as count:
 count.write("once\n")
data=(b"entry-name-with-details\n"*900000)[:18*1024*1024]
view=memoryview(data)
total=0
while view:
 written=os.write(1,view)
 total+=written
 view=view[written:]
pathlib.Path("listing-produced.bytes").write_text(str(total))'"#
            }),
        },
        Reply::Text("LARGE_LISTING_FINISHED"),
        Reply::Text("LARGE_LISTING_LATER_TURN"),
        Reply::Text("LARGE_LISTING_RESUMED"),
    ]);
    let profile = Profile::new("large-listing-recovery", Some(provider.url()), false);
    full_access(&profile);
    provider.retain_requests(&profile);
    let first = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], LARGE_OUTPUT_WATCHDOG);
    first.submit("Run the fixture directory listing and summarize its bounded result.");
    until_large_output(&first, "LARGE_LISTING_FINISHED");
    committed(&profile, 1, &first);
    assert_eq!(
        std::fs::read_to_string(profile.workspace().join("listing-produced.bytes")).unwrap(),
        (18 * 1024 * 1024).to_string()
    );
    let request = provider.request(1);
    let result = pty_harness::tool_result(&request, "large-listing");
    assert!(
        result.len() < 256 * 1024,
        "model result must be bounded: {}",
        result.len()
    );
    assert!(!result.contains("tool_failed"), "{result}");
    first.submit("Finish another ordinary turn after the large listing.");
    first.until("LARGE_LISTING_LATER_TURN");
    committed(&profile, 2, &first);
    let session = profile.only_session_id();
    first.finish();
    let mut resumed = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        LARGE_OUTPUT_WATCHDOG,
    );
    assert_eq!(provider.request_count(), 3, "resume does not rerun the listing");
    // Resume replays the saved 18 MiB command output before it takes new
    // input. That replay alone takes about 5.6 s on 2 vCPUs (3.4 s on 4), so
    // wait for it before sending the fresh turn.
    if !pty_harness::contains(&resumed.startup, b"LARGE_LISTING_LATER_TURN") {
        let replayed = until_large_output(&resumed, "LARGE_LISTING_LATER_TURN");
        resumed.startup.extend_from_slice(&replayed);
    }
    let before = json!({
        "request_count": provider.request_count(),
        "shepherd_status": format!("{:?}", resumed.shepherd.child.try_wait()),
        "startup_has_previous_answer": pty_harness::contains(&resumed.startup, b"LARGE_LISTING_LATER_TURN"),
    });
    let response_started = Instant::now();
    resumed.submit("Continue with a fresh request after large-output replay.");
    // What would poison this turn is checked directly below: the listing
    // runs once and the request stays small. How long the answer takes is
    // machine speed, so the wait is the scenario's hang guard.
    let bytes = pty_harness::read_master_until(&resumed.master, resumed.remaining(), |bytes| {
        pty_harness::contains(bytes, b"LARGE_LISTING_RESUMED")
    });
    let mut replay = resumed.startup.clone();
    replay.extend_from_slice(&bytes);
    let answered = pty_harness::contains(&bytes, b"LARGE_LISTING_RESUMED");
    let restored = pty_harness::contains(&replay, b"LARGE_LISTING_LATER_TURN");
    if !answered || !restored {
        std::fs::write(
            profile.home().join("large-resume-startup.internal.trogonai.md"),
            &resumed.startup,
        )
        .unwrap();
        std::fs::write(
            profile.home().join("large-resume-observed.internal.trogonai.md"),
            &bytes,
        )
        .unwrap();
        let phase = json!({"before_submit": before, "response_elapsed_ms": response_started.elapsed().as_millis(),
            "request_count_after": provider.request_count(),
            "shepherd_status_after": format!("{:?}", resumed.shepherd.child.try_wait()),
            "queue_after": queue(&profile)})
        .to_string();
        eprintln!("large resume phase: {phase}");
        std::fs::write(profile.home().join("large-resume-phase.internal.trogonai.md"), phase).unwrap();
    }
    assert!(
        answered,
        "the TUI did not show LARGE_LISTING_RESUMED: {}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        restored,
        "the saved final answer was not replayed: {}",
        String::from_utf8_lossy(&replay)
    );
    committed(&profile, 3, &resumed);
    resumed.finish();
    assert_eq!(provider.request_count(), 4);
    assert!(serde_json::to_vec(&provider.request(3)).unwrap().len() < 512 * 1024);
    assert_eq!(
        std::fs::read_to_string(profile.workspace().join("listing-executions")).unwrap(),
        "once\n",
        "reopening and continuing must not execute the large source again"
    );
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn rejected_input_is_not_reflushed_by_reopen_or_explicit_pending_queue_resume() {
    const TEST: &str = "rejected_input_is_not_reflushed_by_reopen_or_explicit_pending_queue_resume";
    const POISON: &str = "PERMANENTLY_REJECTED_FIXTURE_INPUT";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("POISON_SEED"),
        Reply::Refusal("permanent-fixture-refusal"),
        Reply::Text("AFTER_POISON_FIRST"),
        Reply::Text("AFTER_POISON_SECOND"),
    ]);
    let profile = Profile::new("rejected-input-recovery", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first =
        pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], pty_harness::SCENARIO_WATCHDOG);
    first.submit("Save the conversation before the rejected input.");
    first.until("POISON_SEED");
    committed(&profile, 1, &first);
    first.submit(POISON);
    first.wait_until("the rejected input is queued as interrupted", || {
        queue_if_written(&profile).is_some_and(|queue| {
            queue["records"]
                .as_array()
                .unwrap()
                .iter()
                .any(|record| record["input"]["text"] == POISON && record["phase"] == "interrupted")
        })
    });
    assert_eq!(provider.request_count(), 2);
    assert!(
        queue(&profile)["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|record| record["input"]["text"] == POISON && record["phase"] == "interrupted")
    );
    let session = profile.only_session_id();
    first.finish();
    for (answer, prompt) in [
        ("AFTER_POISON_FIRST", "Continue after rejection."),
        ("AFTER_POISON_SECOND", "Continue after a second process reopen."),
    ] {
        let expected_before = provider.request_count();
        let committed_before = profile.committed_turn_count();
        let resumed = pty_harness::AcceptancePty::start_with_watchdog(
            TEST,
            &profile,
            &["resume", "--id", &session],
            &[],
            pty_harness::SCENARIO_WATCHDOG,
        );
        resumed.submit("/queue resume");
        pty_harness::read_master_for(&resumed.master, Duration::from_millis(200));
        assert_eq!(
            provider.request_count(),
            expected_before,
            "rejected work must not be retried automatically"
        );
        resumed.submit(prompt);
        resumed.until(answer);
        committed(&profile, committed_before + 1, &resumed);
        let request = provider.request(expected_before);
        assert!(
            !serde_json::to_string(&request).unwrap().contains(POISON),
            "rejected input re-entered the next provider request"
        );
        if answer == "AFTER_POISON_SECOND" {
            resumed.submit("/queue discard");
            resumed.wait_until("the rejected queue record is discarded", || {
                queue(&profile)["records"].as_array().unwrap().is_empty()
            });
            assert!(queue(&profile)["records"].as_array().unwrap().is_empty());
        }
        resumed.finish();
    }
    assert_eq!(provider.request_count(), 4);
    terminal_acceptance::persist_requests(&profile, &provider);
}

fn seed_large_conversation(profile: &Profile, session: &str) -> String {
    let directory = profile.home().join(".trogonai-agent/sessions").join(session);
    let metadata_path = directory.join("session.json");
    let previous: Value = serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
    assert_eq!(previous["id"], session);
    let workspace =
        trogonai_harness_session::layout::WorkspaceRoot::new(profile.workspace().to_str().unwrap()).unwrap();
    let metadata = SessionMetadata::new(
        SessionId::new(session).unwrap(),
        workspace.clone(),
        workspace,
        UnixMillis::new(previous["created_at_ms"].as_i64().unwrap()),
        ModelId::new("pty/model").unwrap(),
    );
    let encoded = encode_session_metadata(&metadata).unwrap();
    assert_eq!(decode_session_metadata(&encoded).unwrap(), metadata);
    std::fs::write(&metadata_path, encoded).unwrap();
    // The recovery record names the log the seed replaces, so it goes too.
    match std::fs::remove_file(directory.join("recovery.json")) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("the replaced log's recovery record is removable: {error}"),
    }
    let events_path = directory.join("events.jsonl");
    let mut output = std::io::BufWriter::new(std::fs::File::create(&events_path).unwrap());
    let payload = "r".repeat(3 * 1024 * 1024);
    let mut seq = 0;
    for index in 0..4 {
        for event in [
            ConversationEvent::User(ConversationUser {
                text: format!("Large replay source turn {index}"),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            }),
            ConversationEvent::Assistant(ConversationAssistant {
                text: format!("LARGE_REPLAY_SAVED_ANSWER_{index}"),
                provider_replay: Some(ProviderReplay {
                    source: ProviderSelection {
                        provider: ProviderId::Gateway,
                        model: ModelId::new("archive/model").unwrap(),
                    },
                    parts_json: json!([{"type":"reasoning","text":payload}]).to_string(),
                }),
                standalone_response: false,
            }),
            ConversationEvent::TurnCompleted(ConversationTurnCompleted {
                definition: None,
                files: Vec::new(),
                turn_summary: None,
            }),
        ] {
            seq += 1;
            let frame = encode_conversation_frame(&ConversationEnvelope {
                compatibility_usage_totals: None,
                schema_version: CONVERSATION_SCHEMA_VERSION,
                seq,
                timestamp_ms: 1,
                event,
            })
            .unwrap();
            decode_conversation_envelope(&frame).expect("the native replay frame roundtrips");
            output.write_all(frame.as_bytes()).unwrap();
        }
    }
    output.flush().unwrap();
    for path in [&metadata_path, &events_path] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(std::fs::metadata(events_path).unwrap().len() > 10 * 1024 * 1024);
    session.to_owned()
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_native_resume_from_a_ten_mebibyte_log_accepts_a_new_turn() {
    const TEST: &str = "a_native_resume_from_a_ten_mebibyte_log_accepts_a_new_turn";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Text("LARGE_REPLAY_SEED"),
        Reply::Text("LARGE_REPLAY_NEW_TURN"),
    ]);
    let profile = Profile::new("large-log-recovery", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first =
        pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], pty_harness::SCENARIO_WATCHDOG);
    first.submit("Seed the real native session before extending its log.");
    first.until("LARGE_REPLAY_SEED");
    committed(&profile, 1, &first);
    let session = profile.only_session_id();
    first.finish();
    let session = seed_large_conversation(&profile, &session);
    let resumed = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        pty_harness::SCENARIO_WATCHDOG,
    );
    assert_eq!(provider.request_count(), 1, "history replay is not a model request");
    let mut terminal_bytes = resumed.startup.clone();
    let marker = b"LARGE_REPLAY_SAVED_ANSWER_3";
    if !pty_harness::contains(&terminal_bytes, marker) {
        terminal_bytes.extend(pty_harness::read_master_until(
            &resumed.master,
            resumed.remaining(),
            |bytes| pty_harness::contains(bytes, marker),
        ));
    }
    std::fs::write(
        profile.home().join("replay-terminal.internal.trogonai.md"),
        &terminal_bytes,
    )
    .unwrap();
    assert!(
        pty_harness::contains(&terminal_bytes, marker),
        "the seeded conversation did not actually resume: {}",
        String::from_utf8_lossy(&terminal_bytes)
    );
    resumed.submit("Continue the large saved conversation.");
    terminal_bytes.extend(resumed.until("LARGE_REPLAY_NEW_TURN"));
    resumed.finish();
    std::fs::write(
        profile.home().join("replay-terminal.internal.trogonai.md"),
        &terminal_bytes,
    )
    .unwrap();
    assert_eq!(provider.request_count(), 2);
    assert_eq!(
        profile.only_session_id(),
        session,
        "resume must retain the original session"
    );
    let request = provider.request(1);
    let bytes = serde_json::to_vec(&request).unwrap();
    assert!(
        bytes.len() < 256 * 1024,
        "unrelated opaque replay must not inflate the request"
    );
    assert!(
        serde_json::to_string(&request)
            .unwrap()
            .contains("LARGE_REPLAY_SAVED_ANSWER_3")
    );
    terminal_acceptance::persist_requests(&profile, &provider);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_resume_refused_for_a_recovery_record_from_a_newer_log_says_so_and_leaves_the_session() {
    const TEST: &str = "a_resume_refused_for_a_recovery_record_from_a_newer_log_says_so_and_leaves_the_session";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![Reply::Text("STALE_RECOVERY_SEED")]);
    let profile = Profile::new("stale-recovery-record", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let first =
        pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], pty_harness::SCENARIO_WATCHDOG);
    first.submit("Seed the real native session before replacing its log.");
    first.until("STALE_RECOVERY_SEED");
    committed(&profile, 1, &first);
    let session = profile.only_session_id();
    first.finish();
    let directory = profile.home().join(".trogonai-agent/sessions").join(&session);
    let record = std::fs::read(directory.join("recovery.json")).expect("the seeded session has a recovery record");
    // A restore from an older copy: a log that never saw the publication the record was written for.
    let session = seed_large_conversation(&profile, &session);
    std::fs::write(directory.join("recovery.json"), &record).unwrap();
    let log_before = std::fs::read(directory.join("events.jsonl")).unwrap();
    let resumed = pty_harness::AcceptancePty::start_with_watchdog(
        TEST,
        &profile,
        &["resume", "--id", &session],
        &[],
        pty_harness::SCENARIO_WATCHDOG,
    );
    let mut terminal_bytes = resumed.startup.clone();
    let notice = b"Could not resume the session";
    if !pty_harness::contains(&terminal_bytes, notice) {
        terminal_bytes.extend(pty_harness::read_master_until(
            &resumed.master,
            resumed.remaining(),
            |bytes| pty_harness::contains(bytes, notice),
        ));
    }
    assert!(
        pty_harness::contains(&terminal_bytes, notice),
        "a refused resume must not open a silent blank screen: {}",
        String::from_utf8_lossy(&terminal_bytes)
    );
    assert!(pty_harness::contains(&terminal_bytes, b"recovery.json"));
    resumed.finish();
    assert_eq!(std::fs::read(directory.join("recovery.json")).unwrap(), record);
    assert_eq!(std::fs::read(directory.join("events.jsonl")).unwrap(), log_before);
}
