//! `TROGONAI_AGENT_JOURNAL=nats`: `trogonai-agent acp` keeps each new
//! session's journal in NATS JetStream, where another process reads it back.

#![cfg(unix)]
#![allow(clippy::expect_used)]

use std::process::Command;
use std::sync::Arc;

use futures_executor::block_on;
use serde_json::json;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_harness_agent::portable_journal::Journal;
use trogonai_harness_host::journal::{JournalId, JournalStore};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_journal_nats::{
    JetStreamJournalStore, JournalStreamConfig, JournalStreamName, JournalSubjectPrefix,
};

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, model_turns, tool_answers, user_texts};
use terminal_acceptance_tests::{Profile, Provider, Reply};

const STREAM: &str = "ACP_JOURNALS";
const SUBJECTS: &str = "acp.journals";
const PROMPT: &str = "remember the harbor code";
const REPLY: &str = "JOURNALED_REPLY";

/// A runtime for the NATS server's container. The container is removed on
/// drop, which needs this runtime, so callers enter it before starting the
/// server and keep the guard until after the server is gone.
fn server_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime for the server")
}

/// Points the agent's journal at `server`.
fn journal_in(command: &mut Command, server: &JetStreamTestServer) {
    command
        .env("TROGONAI_AGENT_JOURNAL", "nats")
        .env("NATS_URL", format!("nats://{}", server.address()))
        .env("NATS_TLS_DISABLED", "1")
        .env("TROGONAI_AGENT_JOURNAL_STREAM", STREAM)
        .env("TROGONAI_AGENT_JOURNAL_SUBJECTS", SUBJECTS);
}

/// An agent journaling to `server`, on a profile of its own.
fn agent(profile: &Profile, server: &JetStreamTestServer) -> AcpClient {
    AcpClient::spawn_with(profile, &profile.workspace(), 1, |command| journal_in(command, server))
}

#[test]
fn an_agent_with_an_empty_home_resumes_a_killed_agents_session_from_nats() {
    let runtime = server_runtime();
    let _entered = runtime.enter();
    let server = runtime.block_on(JetStreamTestServer::start());
    let provider = Provider::with_titles_apart(vec![Reply::Text(REPLY), Reply::Text("SECOND_REPLY")]);
    let first = Profile::new("acp-nats-journal-killed", Some(provider.url()), false);
    let second = Profile::new("acp-nats-journal-resumer", Some(provider.url()), false);
    provider.retain_requests(&second);

    let mut client = agent(&first, &server);
    let session = client.new_session(&first.workspace());
    client.prompt(&session, PROMPT);
    client.kill();

    let mut client = agent(&second, &server);
    client.load_session(&session, &second.workspace());
    client.prompt(&session, "what was the code?");

    let turns = model_turns(&provider);
    let last = turns.last().expect("the second agent asked the model");
    let asked = user_texts(last);
    assert!(asked.iter().any(|text| text.contains(PROMPT)), "{last:#}");
    assert!(last.to_string().contains(REPLY), "{last:#}");
}

#[test]
fn an_agent_with_an_empty_home_resumes_a_turn_killed_mid_tool_without_rerunning_the_tool() {
    const CALL: &str = "call_held";
    let runtime = server_runtime();
    let _entered = runtime.enter();
    let server = runtime.block_on(JetStreamTestServer::start());
    let provider = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: CALL,
            name: "shell_session",
            arguments: json!({
                "action": "run", "command": "echo started >> started.log; sleep 30",
                "profile": "clean", "yield_time_ms": 30_000,
            }),
        },
        Reply::Text("RESUMED_REPLY"),
    ]);
    let first = Profile::new("acp-nats-journal-killed-mid-tool", Some(provider.url()), false);
    let second = Profile::new("acp-nats-journal-mid-tool-resumer", Some(provider.url()), false);
    provider.retain_requests(&second);

    let mut client = agent(&first, &server);
    let session = client.new_session(&first.workspace());
    client.begin_prompt(&session, PROMPT);
    client.allow_until_written(&first.workspace().join("started.log"));
    client.kill();

    let mut client = agent(&second, &server);
    client.load_session(&session, &second.workspace());
    let resumed = client.call(
        "session/prompt",
        json!({
            "sessionId": session,
            "prompt": [{"type": "text", "text": "continue"}],
            "_meta": {"trogonai": {"journalResume": true}},
        }),
    );
    assert!(resumed.get("error").is_none(), "{resumed}");

    let turns = model_turns(&provider);
    let last = turns.last().expect("the second agent asked the model");
    let answers = tool_answers(last, CALL);
    assert_eq!(answers.len(), 1, "{last:#}");
    assert!(answers[0].contains("may have executed"), "{}", answers[0]);
    // The call ran once, on the first agent, and nowhere since.
    let started = std::fs::read_to_string(first.workspace().join("started.log")).expect("the first run's log");
    assert_eq!(started.lines().count(), 1, "{started}");
    assert!(!second.workspace().join("started.log").exists());
}

#[test]
fn an_acp_session_keeps_its_journal_in_nats_for_another_process_to_read() {
    let runtime = server_runtime();
    // The container is removed on drop, which needs the runtime it ran on;
    // this guard outlives the server, so the drop finds it.
    let _entered = runtime.enter();
    let server = runtime.block_on(JetStreamTestServer::start());
    let provider = Provider::with_titles_apart(vec![Reply::Text(REPLY)]);
    let profile = Profile::new("acp-nats-journal", Some(provider.url()), false);
    provider.retain_requests(&profile);

    let session = {
        let mut client = agent(&profile, &server);
        let session = client.new_session(&profile.workspace());
        client.prompt(&session, PROMPT);
        session
    };

    let context = runtime.block_on(server.jetstream());
    let config = JournalStreamConfig::new(
        JournalStreamName::new(STREAM).expect("a stream name"),
        JournalSubjectPrefix::new(SUBJECTS).expect("a subject prefix"),
    );
    let store: Arc<dyn JournalStore> = Arc::new(
        runtime
            .block_on(JetStreamJournalStore::open(
                context,
                config,
                Arc::new(FixedClock::new()),
            ))
            .expect("the agent created the stream"),
    );
    let id = JournalId::new(session).expect("a session id is a journal id");
    // The store does its work on its own connection's runtime, so it is
    // driven from a plain executor, as the agent drives it.
    let journal = block_on(Journal::open(store, id)).expect("the journal opens");

    let history = journal.state().history();
    assert_eq!(history.len(), 1, "{history:?}");
    let turn = format!("{:?}", history[0]);
    assert!(turn.contains(PROMPT), "{turn}");
    assert!(turn.contains(REPLY), "{turn}");
}
