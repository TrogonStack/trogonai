use futures_executor::block_on;
use serde_json::json;
use std::sync::Arc;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;

use super::*;

#[test]
fn parses_rfd_text_blocks_in_append_mode() {
    let params = json!({
        "cwd": "/tmp",
        "systemPrompt": [
            {"type": "text", "text": "You run inside Mini."},
            {"type": "text", "text": "Use browser tools."},
        ],
        "systemPromptMode": "append",
    });
    let prompt = ClientSystemPrompt::parse(Some(&params))
        .expect("valid params")
        .expect("a prompt");
    assert_eq!("You run inside Mini.\n\nUse browser tools.", prompt.as_str());
}

#[test]
fn parses_the_meta_extension_field() {
    let params = json!({"_meta": {"trogonai": {"systemPrompt": [{"type": "text", "text": "From meta."}]}}});
    let prompt = ClientSystemPrompt::parse(Some(&params))
        .expect("valid params")
        .expect("a prompt");
    assert_eq!("From meta.", prompt.as_str());
}

#[test]
fn absent_system_prompt_is_not_an_error() {
    let params = json!({"cwd": "/tmp"});
    assert_eq!(None, ClientSystemPrompt::parse(Some(&params)).expect("valid params"));
    assert_eq!(None, ClientSystemPrompt::parse(None).expect("valid params"));
}

#[test]
fn rejects_invalid_combinations_before_a_session_exists() {
    let cases: &[(Value, ClientSystemPromptError)] = &[
        (json!({"systemPrompt": []}), ClientSystemPromptError::EmptySystemPrompt),
        (
            json!({"systemPrompt": [{"type": "text", "text": " "}]}),
            ClientSystemPromptError::BlankSystemPrompt,
        ),
        (
            json!({"systemPrompt": "text"}),
            ClientSystemPromptError::InvalidSystemPrompt,
        ),
        (
            json!({"systemPrompt": [{"type": "image", "data": "x"}]}),
            ClientSystemPromptError::UnsupportedSystemPromptBlock,
        ),
        (
            json!({"systemPromptMode": "append"}),
            ClientSystemPromptError::SystemPromptModeWithoutPrompt,
        ),
        (
            json!({
                "systemPrompt": [{"type": "text", "text": "x"}],
                "systemPromptMode": "override",
            }),
            ClientSystemPromptError::UnsupportedSystemPromptMode,
        ),
        (
            json!({
                "systemPrompt": [{"type": "text", "text": "a"}],
                "_meta": {"trogonai": {"systemPrompt": [{"type": "text", "text": "b"}]}},
            }),
            ClientSystemPromptError::DuplicateSystemPrompt,
        ),
        (
            json!({"systemPrompt": [{"type": "text", "text": "a\u{0}b"}]}),
            ClientSystemPromptError::InvalidSystemPromptText,
        ),
    ];
    for (params, expected) in cases {
        assert_eq!(
            Err(expected.clone()),
            ClientSystemPrompt::parse(Some(params)),
            "{params}"
        );
    }
}

#[test]
fn rejects_a_prompt_over_the_size_limit() {
    let oversized = "x".repeat(MAX_BYTES + 1);
    let params = json!({"systemPrompt": [{"type": "text", "text": oversized}]});
    assert_eq!(
        Err(ClientSystemPromptError::SystemPromptTooLarge),
        ClientSystemPrompt::parse(Some(&params))
    );
}

#[test]
fn composes_after_host_instructions() {
    let client = ClientSystemPrompt("client".to_owned());
    assert_eq!("host", ClientSystemPrompt::compose("host", None));
    assert_eq!(
        "host\n\n<client_instructions>\nclient\n</client_instructions>",
        ClientSystemPrompt::compose("host", Some(&client))
    );
    assert_eq!(
        "<client_instructions>\nclient\n</client_instructions>",
        ClientSystemPrompt::compose("", Some(&client))
    );
}

fn capability() -> SessionChildCapability {
    let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR) as Arc<dyn PrivateDirHandle>;
    block_on(SessionChildCapability::init(dir, "/s", Mode::Writable)).expect("a capability over a private directory")
}

#[test]
fn a_prompt_of_exactly_the_size_limit_survives_a_restore() {
    let mut cap = capability();
    let text = "a".repeat(MAX_BYTES);
    let prompt = ClientSystemPrompt(text.clone());
    block_on(prompt.persist(&mut cap)).expect("a write that lands");

    let restored = block_on(ClientSystemPrompt::load(&mut cap))
        .expect("a read that lands")
        .expect("a persisted prompt");
    assert_eq!(MAX_BYTES, restored.as_str().len());
    assert_eq!(text, restored.as_str());
}

#[test]
fn a_session_with_no_persisted_prompt_restores_none() {
    let mut cap = capability();
    assert_eq!(
        None,
        block_on(ClientSystemPrompt::load(&mut cap)).expect("a read that lands")
    );
}
