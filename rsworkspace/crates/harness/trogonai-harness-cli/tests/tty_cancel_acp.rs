//! Drives the real `trogonai-agent acp` binary: a `tty: true` shell run that
//! is still running when its turn is cancelled does not outlive the cancel.
#![allow(clippy::expect_used)]

use std::time::{Duration, Instant};

use serde_json::json;

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::AcpClient;
use terminal_acceptance_tests::{Profile, Provider, Reply};

/// The dispatcher's cancel deadline plus the time a force close may take.
const GONE_WITHIN: Duration = Duration::from_secs(20);

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[test]
fn acp_a_tty_run_cancelled_mid_command_does_not_outlive_the_cancel() {
    let provider = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: "call_tty",
            name: "shell_session",
            arguments: json!({
                "action": "run", "command": "echo $$ > pid.txt; exec sleep 600",
                "profile": "clean", "tty": true, "yield_time_ms": 30_000,
            }),
        },
        Reply::Text("SECOND_REPLY"),
    ]);
    let profile = Profile::new("tty-cancel", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let session = client.new_session(&profile.workspace());
    let prompt = client.begin_prompt(&session, "start a long tty command");
    let pid_file = profile.workspace().join("pid.txt");
    client.allow_until_written(&pid_file);
    let pid = std::fs::read_to_string(&pid_file)
        .expect("the command wrote its pid")
        .trim()
        .to_owned();
    assert!(alive(&pid), "the command is running before the cancel");

    let cancelled = Instant::now();
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId": session}}));
    while alive(&pid) && cancelled.elapsed() < GONE_WITHIN {
        std::thread::sleep(Duration::from_millis(100));
    }
    let still_running = alive(&pid);
    let gone_after = cancelled.elapsed();
    if still_running {
        let _ = std::process::Command::new("kill").args(["-9", &pid]).status();
    }
    let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| client.finish_prompt(prompt)));
    eprintln!(
        "command {} {gone_after:?} after the cancel; the turn {}",
        if still_running { "still running" } else { "gone" },
        if finished.is_ok() {
            format!("ended {:?} after it", cancelled.elapsed())
        } else {
            format!("had not ended {:?} after it", cancelled.elapsed())
        }
    );
    assert!(!still_running, "pid {pid} still ran {GONE_WITHIN:?} after the cancel");
    assert!(finished.is_ok(), "the cancelled turn never ended");
}
