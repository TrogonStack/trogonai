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

use acp_client::{AcpClient, model_turns, user_texts};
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

/// Project notes, the earlier-sessions note, a named skill and a turn that
/// rewrites the notes all add text to a turn; none of it may change what an
/// earlier request already sent.
#[test]
fn acp_chat_requests_keep_their_prefix_with_notes_session_history_and_a_skill() {
    let provider = Provider::new(vec![
        Reply::Text("An earlier session."),
        // The notes review that runs before the next new session's first turn.
        Reply::Text("Run the tests.\n"),
        Reply::Text("The notes say to run the tests."),
        Reply::Tool {
            id: "call_notes",
            name: "write_file",
            arguments: json!({"path": ".memory/NOTES.md", "content": "Run the tests, then the linter.\n"}),
        },
        Reply::Text("Checked and noted."),
        Reply::Text("Nothing else to do."),
        Reply::Text("Still here after the restart."),
    ]);
    let profile = Profile::new("chat-cache-prefix-notes", Some(provider.url()), false);
    profile.enable_project_context();
    profile.set_setting("project_notes", json!(true));
    profile.set_setting("session_history", json!(true));
    let workspace = profile.workspace();
    std::fs::create_dir_all(workspace.join(".memory")).unwrap();
    std::fs::write(workspace.join(".memory/NOTES.md"), "Run the tests.\n").unwrap();
    let skill = workspace.join(".agents/skills/cache-proof");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: cache-proof\ndescription: Check cache behavior.\n---\nInspect the actual source before answering.\n",
    )
    .unwrap();
    provider.retain_requests(&profile);

    let mut client = AcpClient::spawn(&profile, &workspace);
    let earlier = client.new_session(&workspace);
    let answer = client.prompt(&earlier, "Start something.");
    assert!(answer.get("error").is_none(), "{answer}");
    let first = model_turns(&provider).len();
    let session = client.new_session(&workspace);
    for text in [
        "What do the notes say?",
        "$cache-proof check it and note it.",
        "Anything else?",
    ] {
        let answer = client.prompt(&session, text);
        assert!(answer.get("error").is_none(), "{answer}");
    }
    client.input = None;
    drop(client);

    let mut client = AcpClient::spawn(&profile, &workspace);
    let loaded = client.call(
        "session/load",
        json!({"sessionId": session, "cwd": workspace, "mcpServers": []}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    let answer = client.prompt(&session, "After the restart?");
    assert!(answer.get("error").is_none(), "{answer}");

    let requests = model_turns(&provider);
    let requests = &requests[first..];
    assert_eq!(
        5,
        requests.len(),
        "a plain turn, a tool turn, a plain one, then one after the restart"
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

/// A turn that delegates to a child adds the child's report as a tool result;
/// the parent's later requests must still repeat what they sent before.
#[test]
fn acp_chat_requests_keep_their_prefix_across_a_subagent_turn() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "call_child",
            name: "subagent",
            arguments: json!({"command": {"create": {
                "name": "counter", "mode": "one_off", "prompt": "Say how many files the workspace holds."
            }}}),
        },
        Reply::Text("The workspace holds one file."),
        Reply::Text("The child counted one file."),
        Reply::Text("Nothing else to do."),
        Reply::Text("Still here after the restart."),
    ]);
    let profile = Profile::new("chat-cache-prefix-subagent", Some(provider.url()), false);
    profile.enable_project_context();
    let workspace = profile.workspace();
    std::fs::write(workspace.join("notes.txt"), "hello\n").unwrap();
    provider.retain_requests(&profile);

    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    for text in ["Ask a child to count the files.", "Anything else?"] {
        let answer = client.prompt(&session, text);
        assert!(answer.get("error").is_none(), "{answer}");
    }
    client.input = None;
    drop(client);

    let mut client = AcpClient::spawn(&profile, &workspace);
    let loaded = client.call(
        "session/load",
        json!({"sessionId": session, "cwd": workspace, "mcpServers": []}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    let answer = client.prompt(&session, "After the restart?");
    assert!(answer.get("error").is_none(), "{answer}");

    let (parent, child): (Vec<_>, Vec<_>) = model_turns(&provider)
        .into_iter()
        .partition(|request| user_texts(request).iter().any(|text| text.contains("Ask a child")));
    assert_eq!(
        (4, 1),
        (parent.len(), child.len()),
        "the delegating turn twice, a plain one, one after the restart; the child once"
    );
    assert!(
        child[0].to_string().contains("Say how many files"),
        "the child's request carries its task: {}",
        child[0]
    );
    for (index, pair) in parent.windows(2).enumerate() {
        assert_prefix_kept(
            &pair[0],
            &pair[1],
            "messages",
            &["tools", "model"],
            &format!("parent request {}", index + 1),
        );
    }
}
