//! Drives the real `trogonai-agent acp` binary: a correction steered into a running turn
//! is replayed to the model in every later request in the envelope it first
//! arrived in.
#![allow(clippy::expect_used)]

use std::time::{Duration, Instant};

use serde_json::json;

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, FRAME_WAIT, model_turns, user_texts};
use terminal_acceptance_tests::{Profile, Provider, Reply};

#[test]
fn acp_a_later_turn_replays_an_earlier_steer_in_the_envelope_it_first_arrived_in() {
    let provider = Provider::with_titles_apart(vec![
        Reply::HeldText("FIRST_REPLY"),
        Reply::Text("SECOND_REPLY"),
        Reply::Text("THIRD_REPLY"),
    ]);
    let profile = Profile::new("steer-replay", Some(provider.url()), false);
    provider.retain_requests(&profile);
    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let session = client.new_session(&profile.workspace());

    let first = client.begin_prompt(&session, "first request");
    let deadline = Instant::now() + FRAME_WAIT;
    while model_turns(&provider).is_empty() {
        assert!(Instant::now() < deadline, "the first model request never arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
    let steered = client.call(
        "_libtrogonai/steer",
        json!({"sessionId": session, "operationId": "r-turn", "messageId": "steer-1", "prompt": "use tabs"}),
    );
    assert!(steered.get("error").is_none(), "{steered}");
    provider.finish_held_request(provider.request_count());
    client.finish_prompt(first);
    client.prompt(&session, "third request");

    let enveloped = trogonai_harness_agent::runtime_execution_memory::steering_message("use tabs");
    let turns = model_turns(&provider);
    assert_eq!(turns.len(), 3, "{turns:?}");
    let live = user_texts(&turns[1]);
    assert!(live.contains(&enveloped), "{live:?}");
    let replayed = user_texts(&turns[2]);
    assert_eq!(
        replayed
            .iter()
            .filter(|text| text.contains("use tabs"))
            .collect::<Vec<_>>(),
        vec![&enveloped],
        "{replayed:?}"
    );
}

/// Runs a turn up to a shell call, steers it there, ends the agent with
/// `end`, and returns the user messages a fresh agent's next prompt sends.
fn user_texts_after_ending_a_steered_tool(label: &str, end: fn(&mut AcpClient)) -> Vec<String> {
    let provider = Provider::with_titles_apart(vec![
        // `Reply::Shell` yields after a second, which two saved steers can
        // outlast on a slow disk: the turn would reach the model before `end`.
        Reply::Tool {
            id: "call_held",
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
    client.begin_prompt(&session, "first request");
    client.allow_until_written(&profile.workspace().join("started.log"));
    for (id, text) in [("steer-1", "use tabs"), ("steer-2", "and no semicolons")] {
        let steered = client.call(
            "_libtrogonai/steer",
            json!({"sessionId": session, "operationId": "r-turn", "messageId": id, "prompt": text}),
        );
        assert_eq!(steered["result"]["delivery"], "queued", "{steered}");
    }
    end(&mut client);
    drop(client);

    let mut restarted = AcpClient::spawn(&profile, &profile.workspace());
    let loaded = restarted.call(
        "session/load",
        json!({"sessionId": session, "cwd": profile.workspace(), "mcpServers": []}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    restarted.prompt(&session, "second request");
    user_texts(
        model_turns(&provider)
            .last()
            .expect("the second request reached the model"),
    )
}

fn assert_each_steer_is_shown_once_in_order(texts: &[String]) {
    let at = |text: &str| {
        let found: Vec<_> = (0..texts.len()).filter(|index| texts[*index].contains(text)).collect();
        assert_eq!(found.len(), 1, "{text}: {texts:#?}");
        found[0]
    };
    assert!(at("first request") < at("use tabs"), "{texts:#?}");
    assert!(at("use tabs") < at("and no semicolons"), "{texts:#?}");
    assert!(at("and no semicolons") < at("second request"), "{texts:#?}");
}

#[test]
fn acp_a_steer_answered_queued_while_a_tool_runs_survives_a_kill() {
    let texts = user_texts_after_ending_a_steered_tool("steer-kill", |client| {
        client.child.kill().expect("the agent is killed");
    });
    assert_each_steer_is_shown_once_in_order(&texts);
}

#[test]
fn acp_a_steer_answered_queued_while_a_tool_runs_survives_the_client_disconnecting() {
    let texts = user_texts_after_ending_a_steered_tool("steer-eof", |client| {
        client.input = None;
    });
    assert_each_steer_is_shown_once_in_order(&texts);
}
