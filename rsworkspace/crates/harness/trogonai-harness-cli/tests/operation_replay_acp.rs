//! Drives the real `trogonai-agent acp` binary: a prompt a client named is
//! answered from what the session kept when a fresh process is sent it again.
#![allow(clippy::expect_used)]

use serde_json::{Value, json};

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::AcpClient;
use terminal_acceptance_tests::{Profile, Provider, Reply};

const COMMAND: &str = "echo started >> started.log; sleep 10";

struct Session {
    provider: Provider,
    profile: Profile,
    version: u16,
    id: String,
}

impl Session {
    fn open(label: &str, version: u16, replies: Vec<Reply>) -> (Self, AcpClient) {
        let provider = Provider::with_titles_apart(replies);
        let profile = Profile::new(label, Some(provider.url()), false);
        Self::start(provider, profile, version)
    }

    fn start(provider: Provider, profile: Profile, version: u16) -> (Self, AcpClient) {
        provider.retain_requests(&profile);
        let mut client = AcpClient::spawn_version(&profile, &profile.workspace(), version);
        let id = client.new_session(&profile.workspace());
        let session = Self {
            provider,
            profile,
            version,
            id,
        };
        (session, client)
    }

    /// A session whose named first prompt was killed while its tool ran.
    fn killed_in_a_tool(label: &str, version: u16) -> Self {
        let (session, mut client) = Self::open(
            label,
            version,
            vec![
                Reply::Shell {
                    id: "call_held",
                    command: COMMAND,
                },
                Reply::Text("SECOND_REPLY"),
                Reply::Text("THIRD_REPLY"),
            ],
        );
        client.send(&json!({"jsonrpc":"2.0","id":"first","method":"session/prompt","params":session.named("op-1", "first request")}));
        client.allow_until_written(&session.started());
        client.child.kill().expect("the agent is killed");
        session
    }

    fn started(&self) -> std::path::PathBuf {
        self.profile.workspace().join("started.log")
    }

    fn named(&self, operation: &str, text: &str) -> Value {
        let mut params = json!({"sessionId": self.id, "prompt": [{"type": "text", "text": text}]});
        match self.version {
            1 => params["_meta"] = json!({"trogonai": {"operationId": operation}}),
            _ => params["idempotencyKey"] = json!(operation),
        }
        params
    }

    /// A fresh process with the session restored.
    fn restart(&self) -> AcpClient {
        let mut client = AcpClient::spawn_version(&self.profile, &self.profile.workspace(), self.version);
        let method = if self.version == 1 {
            "session/load"
        } else {
            "session/resume"
        };
        let restored = client.call(
            method,
            json!({"sessionId": self.id, "cwd": self.profile.workspace(), "mcpServers": []}),
        );
        assert!(restored.get("error").is_none(), "{restored}");
        client
    }

    /// The requests turns made, which a session title's does not count among.
    /// Not told apart by their tools: a turn continued after a call with an
    /// unknown outcome is offered none.
    fn turn_requests(&self) -> Vec<String> {
        self.provider
            .requests()
            .iter()
            .map(Value::to_string)
            .filter(|request| request.contains("Runtime context: permission mode"))
            .collect()
    }

    fn requests(&self) -> usize {
        self.turn_requests().len()
    }

    fn times_run(&self) -> usize {
        std::fs::read_to_string(self.started())
            .unwrap_or_default()
            .lines()
            .count()
    }
}

/// Sends a prompt and waits for the turn to end, on either version.
fn run(client: &mut AcpClient, params: Value) -> Value {
    let answer = client.call("session/prompt", params);
    if answer["result"].get("messageId").is_some() {
        client.wait_until_idle();
    }
    answer
}

fn a_finished_prompt_is_answered_again(label: &str, version: u16) {
    let (session, mut client) = Session::open(label, version, vec![Reply::Text("DONE"), Reply::Text("AGAIN")]);
    let first = run(&mut client, session.named("op-1", "first request"));
    assert!(first.get("error").is_none(), "{first}");
    drop(client);

    let mut restarted = session.restart();
    let retried = restarted.call("session/prompt", session.named("op-1", "first request"));
    assert_eq!(
        retried["result"], first["result"],
        "the retry is answered as the first was"
    );
    assert_eq!(session.requests(), 1, "the model was not asked again");

    let reused = restarted.call("session/prompt", session.named("op-1", "another request"));
    let refused = if version == 1 { -32022 } else { -32602 };
    assert_eq!(reused["error"]["code"], refused, "{reused}");
    assert_eq!(session.requests(), 1);
}

#[test]
fn a_finished_version_one_operation_is_answered_again_after_a_restart() {
    a_finished_prompt_is_answered_again("op-done-1", 1);
}

#[test]
fn a_finished_version_two_key_is_answered_again_after_a_restart() {
    a_finished_prompt_is_answered_again("op-done-2", 2);
}

fn assert_unknown_outcome_replay(label: &str, reply: Reply) {
    let provider = Provider::new(vec![reply, Reply::Text("AGAIN")]);
    let profile = Profile::new(label, Some(provider.url()), false);
    profile.update_settings(|settings| settings["providers"]["pty"]["unknown_outcome"] = json!("stop"));
    let (session, mut client) = Session::start(provider, profile, 1);
    let prompt = session.named("op-1", "first request");
    let first = run(&mut client, prompt.clone());
    assert_eq!(first["error"]["data"]["code"], "PROVIDER_OUTCOME_UNKNOWN", "{first}");

    let retried = run(&mut client, prompt.clone());
    assert_eq!(retried["error"], first["error"], "{retried}");
    drop(client);

    let mut restarted = session.restart();
    let restored = run(&mut restarted, prompt);
    assert_eq!(restored["error"], first["error"], "{restored}");
    drop(restarted);
    assert_eq!(session.provider.request_count(), 1, "the provider was asked only once");
}

#[test]
fn a_version_one_operation_replays_an_unknown_outcome_after_partial_text() {
    assert_unknown_outcome_replay("op-partial", Reply::Interrupted("partial answer"));
}

#[test]
fn a_version_one_operation_replays_an_unknown_outcome_before_headers() {
    assert_unknown_outcome_replay("op-no-headers", Reply::DropBeforeHeaders);
}

#[test]
fn a_truncated_version_one_operation_is_answered_again_with_the_stop_reason_and_usage_it_ended_with() {
    let (session, mut client) = Session::open(
        "op-truncated",
        1,
        vec![Reply::TruncatedText("PART"), Reply::Text("AGAIN")],
    );
    let first = run(&mut client, session.named("op-1", "first request"));
    assert_eq!(first["result"]["stopReason"], "max_tokens", "{first}");
    assert!(first["result"]["_meta"]["trogonai"]["usage"].is_object(), "{first}");
    drop(client);

    let mut restarted = session.restart();
    let retried = restarted.call("session/prompt", session.named("op-1", "first request"));
    assert_eq!(retried["result"], first["result"], "{retried}");
    assert_eq!(session.requests(), 1);
}

#[test]
fn a_version_one_operation_killed_in_a_tool_is_continued_without_running_the_tool_again() {
    let session = Session::killed_in_a_tool("op-kill-1", 1);

    let mut restarted = session.restart();
    let retried = run(&mut restarted, session.named("op-1", "first request"));
    assert_eq!(retried["result"]["stopReason"], "end_turn", "{retried}");
    assert_eq!(session.requests(), 2, "the turn was continued once");
    assert_eq!(session.times_run(), 1, "the tool was not run again");
    let continued = session.turn_requests().pop().expect("the continued request");
    assert!(continued.contains("may have executed"), "{continued}");
    assert_eq!(continued.matches("first request").count(), 1, "{continued}");
    drop(restarted);

    let mut again = session.restart();
    let third = again.call("session/prompt", session.named("op-1", "first request"));
    assert_eq!(third["result"]["stopReason"], "end_turn", "{third}");
    assert_eq!(session.requests(), 2, "the finished turn was answered, not run");
}

#[test]
fn a_version_two_key_killed_in_a_tool_is_answered_with_its_message_id_and_no_second_turn() {
    let (session, mut client) = Session::open(
        "op-kill-2",
        2,
        vec![
            Reply::Shell {
                id: "call_held",
                command: COMMAND,
            },
            Reply::Text("SECOND_REPLY"),
        ],
    );
    let first = client.call("session/prompt", session.named("op-1", "first request"));
    assert!(first["result"]["messageId"].is_string(), "{first}");
    client.allow_until_written(&session.started());
    client.child.kill().expect("the agent is killed");
    drop(client);

    let mut restarted = session.restart();
    let retried = restarted.call("session/prompt", session.named("op-1", "first request"));
    assert_eq!(retried["result"], first["result"], "{retried}");
    assert_eq!(session.requests(), 1, "no second turn was run");

    // The next prompt gives the interrupted turn up, and the key still names it.
    run(&mut restarted, session.named("op-2", "second request"));
    drop(restarted);
    let mut again = session.restart();
    let third = again.call("session/prompt", session.named("op-1", "first request"));
    assert_eq!(third["result"], first["result"], "{third}");
    assert_eq!(session.requests(), 2);
}

#[test]
fn a_killed_version_one_operation_a_new_prompt_gave_up_is_not_run_again() {
    let session = Session::killed_in_a_tool("op-given-up", 1);

    let mut restarted = session.restart();
    let next = run(&mut restarted, session.named("op-2", "second request"));
    assert_eq!(next["result"]["stopReason"], "end_turn", "{next}");
    let asked = session.requests();
    for _ in 0..2 {
        let retried = restarted.call("session/prompt", session.named("op-1", "first request"));
        assert_eq!(retried["result"]["stopReason"], "cancelled", "{retried}");
        assert_eq!(session.requests(), asked, "a turn given up is not run again");
        drop(restarted);
        restarted = session.restart();
    }
    assert_eq!(session.times_run(), 1);
}

#[test]
fn a_version_one_operation_continued_outside_acp_is_not_run_again() {
    let session = Session::killed_in_a_tool("op-ask", 1);

    let continued = AcpClient::command(&session.profile, &session.profile.workspace())
        .args([
            "ask",
            "--json",
            "--model",
            "pty/model",
            "--resume",
            &session.id,
            "--continue-recovery",
        ])
        .output()
        .expect("the real trogonai binary runs");
    assert!(continued.status.success(), "{continued:?}");
    let asked = session.requests();
    assert_eq!(asked, 2, "{continued:?}");

    let mut restarted = session.restart();
    let retried = restarted.call("session/prompt", session.named("op-1", "first request"));
    assert!(retried["result"]["stopReason"].is_string(), "{retried}");
    assert_eq!(session.requests(), asked, "the continued turn is not run again");
    assert_eq!(session.times_run(), 1);
}

#[test]
fn a_killed_version_one_operation_a_compaction_gave_up_is_kept_and_not_run_again() {
    let (session, mut client) = Session::open(
        "op-compact",
        1,
        vec![
            Reply::Text("ONE"),
            Reply::Text("TWO"),
            Reply::Shell {
                id: "call_held",
                command: COMMAND,
            },
            Reply::Text("AGAIN"),
        ],
    );
    for text in ["one", "two"] {
        client.prompt(&session.id, text);
    }
    client.send(&json!({"jsonrpc":"2.0","id":"third","method":"session/prompt","params":session.named("op-1", "third request")}));
    client.allow_until_written(&session.started());
    client.child.kill().expect("the agent is killed");
    drop(client);

    let mut restarted = session.restart();
    let compacted = restarted.prompt(&session.id, "/compact");
    assert_eq!(compacted["result"]["stopReason"], "end_turn", "{compacted}");
    let asked = session.requests();
    for _ in 0..2 {
        let retried = restarted.call("session/prompt", session.named("op-1", "third request"));
        assert_eq!(retried["result"]["stopReason"], "cancelled", "{retried}");
        assert_eq!(session.requests(), asked, "the turn is not run again");
        drop(restarted);
        restarted = session.restart();
    }
    assert_eq!(session.times_run(), 1);
}

#[test]
fn a_version_one_operation_another_prompt_continued_is_answered_with_how_it_ended() {
    let session = Session::killed_in_a_tool("op-continued", 1);

    let mut restarted = session.restart();
    let mut params = session.named("op-2", "go on");
    params["_meta"]["trogonai"]["continueRecovery"] = json!(true);
    let next = run(&mut restarted, params);
    assert_eq!(next["result"]["stopReason"], "end_turn", "{next}");
    let asked = session.requests();
    for _ in 0..2 {
        let retried = restarted.call("session/prompt", session.named("op-1", "first request"));
        assert_eq!(retried["result"]["stopReason"], "end_turn", "{retried}");
        assert_eq!(session.requests(), asked, "the continued turn is not run again");
        drop(restarted);
        restarted = session.restart();
    }
}
