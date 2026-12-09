//! Drives the real `trogonai-agent acp` binary against a chat-completions
//! provider and checks that each request repeats the one before it, so a
//! provider's prompt cache keeps matching across turns and a restart.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use serde_json::json;

#[path = "support/acp_client.rs"]
mod acp_client;
#[path = "support/cache_prefix.rs"]
mod cache_prefix;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use acp_client::{AcpClient, model_turns};
use cache_prefix::assert_prefix_kept;
use terminal_acceptance_tests::{Profile, Provider, Reply};

#[test]
fn acp_chat_requests_repeat_the_one_before_across_tool_turns_and_a_restart() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "call_read",
            name: "read_file",
            arguments: json!({"path": "notes.txt"}),
        },
        Reply::Text("The notes say hello."),
        Reply::Tool {
            id: "call_missing",
            name: "read_file",
            arguments: json!({"path": "missing.txt"}),
        },
        Reply::Text("That file is not there."),
        Reply::Text("Nothing else to do."),
        Reply::Text("Still here after the restart."),
    ]);
    let profile = Profile::new("chat-cache-prefix", Some(provider.url()), false);
    profile.enable_project_context();
    std::fs::write(profile.workspace().join("notes.txt"), "hello\n").unwrap();
    provider.retain_requests(&profile);

    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let session = client.new_session(&profile.workspace());
    for text in ["What do the notes say?", "And missing.txt?", "Anything else?"] {
        let answer = client.prompt(&session, text);
        assert!(answer.get("error").is_none(), "{answer}");
    }
    client.input = None;
    drop(client);
    let before_restart = model_turns(&provider).len();

    let mut client = AcpClient::spawn(&profile, &profile.workspace());
    let loaded = client.call(
        "session/load",
        json!({"sessionId": session, "cwd": profile.workspace(), "mcpServers": []}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    let answer = client.prompt(&session, "After the restart?");
    assert!(answer.get("error").is_none(), "{answer}");

    let requests = model_turns(&provider);
    assert_eq!(
        (5, 6),
        (before_restart, requests.len()),
        "two tool turns, a plain one, then one after the restart"
    );
    for (index, pair) in requests.windows(2).enumerate() {
        assert_prefix_kept(
            &pair[0],
            &pair[1],
            "messages",
            &["tools", "model"],
            &format!("request {}", index + 1),
        );
    }
}
