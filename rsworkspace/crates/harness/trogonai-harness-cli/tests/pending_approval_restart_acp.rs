//! Drives the real `trogonai-agent acp` binary: a shell call still waiting on
//! a person's approval when the process is killed never ran, and the session
//! loaded in a fresh process says so; one the person allowed and that was
//! running is still shown as possibly executed.

#![cfg(unix)]
#![allow(clippy::expect_used)]

use std::time::Instant;

use serde_json::{Value, json};

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, FRAME_WAIT, model_turns, tool_answers};
use terminal_acceptance_tests::{Profile, Provider, Reply};

const CALL: &str = "call_unapproved";

/// What happened after the restart.
struct Observed {
    /// The approval questions the fresh process asked, in order.
    questions_after_restart: Vec<Value>,
    /// What the next model request was told the held call returned.
    answer: String,
    /// Whether the held command ever ran.
    ran: bool,
}

/// Where the held call is when the agent is killed.
#[derive(Clone, Copy)]
enum KilledWhile {
    /// Its approval question is still open.
    Asking,
    /// It was allowed and has started running.
    Running,
}

/// Runs a shell call up to `moment`, SIGKILLs the agent, loads the session in
/// a fresh process and prompts again without approving anything.
fn kill_with_a_call(label: &str, moment: KilledWhile) -> Observed {
    let provider = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: CALL,
            name: "shell_session",
            arguments: json!({
                "action": "run", "command": "echo started > started.log; sleep 5; echo ran > ran.log",
                "profile": "clean", "yield_time_ms": 30_000,
            }),
        },
        Reply::Text("SECOND_REPLY"),
        Reply::Text("THIRD_REPLY"),
    ]);
    let profile = Profile::new(label, Some(provider.url()), false);
    provider.retain_requests(&profile);
    let workspace = profile.workspace();

    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.begin_prompt(&session, "first request");
    match moment {
        KilledWhile::Asking => wait_for_question(&mut client),
        KilledWhile::Running => client.allow_until_written(&workspace.join("started.log")),
    }
    client.child.kill().expect("SIGKILL the agent");
    client.child.wait().expect("the agent exits");
    drop(client);

    let mut restarted = AcpClient::spawn(&profile, &workspace);
    let loaded = restarted.call(
        "session/load",
        json!({"sessionId": session, "cwd": workspace, "mcpServers": []}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    let questions_after_restart = prompt_refusing_every_question(&mut restarted, &session, "second request");

    let turns = model_turns(&provider);
    let last = turns.last().expect("the second request reached the model");
    let answer = tool_answers(last, CALL).concat();
    Observed {
        questions_after_restart,
        answer,
        ran: workspace.join("ran.log").exists(),
    }
}

fn wait_for_question(client: &mut AcpClient) {
    let deadline = Instant::now() + FRAME_WAIT;
    loop {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("the call asks for approval before the deadline");
        // Left unanswered: the session writes down what it keeps for an open
        // question before it sends the question.
        if frame["method"] == "session/request_permission" {
            return;
        }
    }
}

/// Prompts, rejecting every approval question, and returns the questions.
fn prompt_refusing_every_question(client: &mut AcpClient, session: &str, text: &str) -> Vec<Value> {
    let id = client.begin_prompt(session, text);
    let mut questions = Vec::new();
    let deadline = Instant::now() + FRAME_WAIT;
    loop {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("the prompt finishes before the deadline");
        if frame["id"] == id && frame.get("method").is_none() {
            assert!(frame.get("error").is_none(), "{frame}");
            return questions;
        }
        if frame["method"] == "session/request_permission" {
            client.answer_permission(&frame, "reject_once");
            questions.push(frame);
        }
    }
}

#[test]
fn acp_a_call_killed_while_waiting_on_approval_is_shown_as_never_run() {
    let observed = kill_with_a_call("pending-approval-kill", KilledWhile::Asking);
    assert!(!observed.ran, "the unapproved command ran");
    assert!(
        observed.questions_after_restart.is_empty(),
        "the fresh process asked again: {:#?}",
        observed.questions_after_restart
    );
    assert!(
        observed.answer.contains("never approved and never ran"),
        "an unapproved call is not shown as never run: {}",
        observed.answer
    );
}

#[test]
fn acp_an_allowed_call_killed_while_running_is_still_shown_as_possibly_executed() {
    let observed = kill_with_a_call("approved-running-kill", KilledWhile::Running);
    assert!(
        observed.questions_after_restart.is_empty(),
        "the fresh process asked again: {:#?}",
        observed.questions_after_restart
    );
    assert!(
        observed.answer.contains("may have executed"),
        "a call that was running is not shown as possibly executed: {}",
        observed.answer
    );
}
