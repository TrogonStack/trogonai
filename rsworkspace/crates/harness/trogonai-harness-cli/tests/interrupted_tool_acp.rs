//! Drives the real `trogonai-agent acp` binary: a shell call that was running
//! when its turn stopped is shown to the next request as a call that may have
//! executed, whether a person cancelled the turn or the client went away.
#![allow(clippy::expect_used)]

use serde_json::json;

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, model_turns, tool_answers};
use terminal_acceptance_tests::{Profile, Provider, Reply};

const CALL: &str = "call_held";

/// How the running turn is stopped.
enum Stop {
    /// The client cancels the turn and prompts again on the same connection.
    Cancel,
    /// The client closes its input, and a fresh process loads the session.
    Disconnect,
}

/// Runs a turn up to a long shell call, stops it, and returns what the next
/// request tells the model that call returned.
fn answer_after_stopping_a_running_tool(label: &str, stop: Stop) -> String {
    let provider = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: CALL,
            name: "shell_session",
            arguments: json!({
                "action": "run", "command": "echo started > started.log; sleep 30",
                "profile": "clean", "yield_time_ms": 30_000,
            }),
        },
        Reply::Text("SECOND_REPLY"),
    ]);
    let profile = Profile::new(label, Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let session = client.new_session(&profile.workspace());
    let prompt = client.begin_prompt(&session, "first request");
    client.allow_until_written(&profile.workspace().join("started.log"));
    let mut client = match stop {
        Stop::Cancel => {
            client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId": session}}));
            client.finish_prompt(prompt);
            client
        }
        Stop::Disconnect => {
            client.input = None;
            drop(client);
            let mut restarted = AcpClient::spawn(&profile, &profile.workspace());
            let loaded = restarted.call(
                "session/load",
                json!({"sessionId": session, "cwd": profile.workspace(), "mcpServers": []}),
            );
            assert!(loaded.get("error").is_none(), "{loaded}");
            restarted
        }
    };
    client.prompt(&session, "second request");
    let turns = model_turns(&provider);
    let last = turns.last().expect("the second request reached the model");
    let answers = tool_answers(last, CALL);
    assert_eq!(answers.len(), 1, "{last:#}");
    answers.concat()
}

fn assert_may_have_executed(answer: &str) {
    assert!(answer.contains("may have executed"), "{answer}");
    assert!(!answer.contains("by user"), "{answer}");
}

#[test]
fn acp_a_tool_running_when_the_client_disconnects_is_shown_as_possibly_executed() {
    assert_may_have_executed(&answer_after_stopping_a_running_tool(
        "interrupted-eof",
        Stop::Disconnect,
    ));
}

#[test]
fn acp_a_tool_running_when_the_turn_is_cancelled_is_shown_as_possibly_executed() {
    assert_may_have_executed(&answer_after_stopping_a_running_tool(
        "interrupted-cancel",
        Stop::Cancel,
    ));
}
