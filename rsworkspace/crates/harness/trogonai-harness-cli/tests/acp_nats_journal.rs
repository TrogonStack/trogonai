//! `TROGONAI_AGENT_JOURNAL=nats`: `trogonai-agent acp` keeps each new
//! session's journal in NATS JetStream, where another process reads it back.

#![cfg(unix)]
#![allow(clippy::expect_used)]

use std::sync::Arc;

use futures_executor::block_on;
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

use acp_client::AcpClient;
use terminal_acceptance_tests::{Profile, Provider, Reply};

const STREAM: &str = "ACP_JOURNALS";
const SUBJECTS: &str = "acp.journals";
const PROMPT: &str = "remember the harbor code";
const REPLY: &str = "JOURNALED_REPLY";

#[test]
fn an_acp_session_keeps_its_journal_in_nats_for_another_process_to_read() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime for the server");
    // The container is removed on drop, which needs the runtime it ran on;
    // this guard outlives the server, so the drop finds it.
    let _entered = runtime.enter();
    let server = runtime.block_on(JetStreamTestServer::start());
    let provider = Provider::with_titles_apart(vec![Reply::Text(REPLY)]);
    let profile = Profile::new("acp-nats-journal", Some(provider.url()), false);
    provider.retain_requests(&profile);

    let session = {
        let mut client = AcpClient::spawn_with(&profile, &profile.workspace(), 1, |command| {
            command
                .env("TROGONAI_AGENT_JOURNAL", "nats")
                .env("NATS_URL", format!("nats://{}", server.address()))
                .env("NATS_TLS_DISABLED", "1")
                .env("TROGONAI_AGENT_JOURNAL_STREAM", STREAM)
                .env("TROGONAI_AGENT_JOURNAL_SUBJECTS", SUBJECTS);
        });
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
