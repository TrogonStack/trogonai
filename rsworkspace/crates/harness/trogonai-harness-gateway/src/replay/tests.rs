use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn observe(builder: &mut ReplayBuilder, event: &str) {
    let parsed: Value = serde_json::from_str(event).expect("json");
    let Value::Object(root) = parsed else {
        panic!("object");
    };
    builder.observe(&root, 0, TextBoundary::Joined).expect("observe");
}

#[test]
fn replay_merges_metadata_across_segments_and_rejects_incomplete_reasoning() {
    let mut builder = ReplayBuilder::new();
    for event in [
        r#"{"type":"reasoning-start","id":"r","providerMetadata":{"anthropic":{"redactedData":"opaque"}}}"#,
        r#"{"type":"reasoning-delta","id":"r","delta":"","providerMetadata":{"anthropic":{"signature":"signed"}}}"#,
        r#"{"type":"reasoning-end","id":"r"}"#,
        r#"{"type":"reasoning-start","id":"r"}"#,
        r#"{"type":"reasoning-delta","id":"r","delta":"","providerMetadata":{"anthropic":{"signature":"second"}}}"#,
        r#"{"type":"reasoning-end","id":"r"}"#,
    ] {
        observe(&mut builder, event);
    }
    let output = builder.finish("", &[]).expect("finish").expect("replay");
    assert!(output.contains("opaque"));
    assert!(output.contains("signed"));
    assert!(output.contains("second"));

    let mut incomplete = ReplayBuilder::new();
    observe(
        &mut incomplete,
        r#"{"type":"reasoning-start","id":"r","providerMetadata":{"anthropic":{"signature":"partial"}}}"#,
    );
    assert_eq!(
        incomplete.finish("", &[]),
        Err(ProviderReplayError::InvalidProviderState)
    );
}

#[test]
fn replay_rejects_late_deltas_after_a_segment_ended() {
    for kind in ["reasoning", "text"] {
        let mut builder = ReplayBuilder::new();
        observe(&mut builder, &format!(r#"{{"type":"{kind}-start","id":"0"}}"#));
        observe(&mut builder, &format!(r#"{{"type":"{kind}-end","id":"0"}}"#));
        assert_eq!(
            builder.observe(
                &serde_json::from_str::<Value>(&format!(r#"{{"type":"{kind}-delta","id":"0","delta":""}}"#))
                    .expect("json")
                    .as_object()
                    .expect("object")
                    .clone(),
                0,
                TextBoundary::Joined
            ),
            Err(ProviderReplayError::InvalidProviderState)
        );
    }
}

#[test]
fn replay_carries_tool_calls_with_provider_metadata() {
    let mut builder = ReplayBuilder::new();
    observe(
        &mut builder,
        r#"{"type":"reasoning-start","id":"r1","providerMetadata":{"openai":{"itemId":"r-reason","reasoningEncryptedContent":"complete"}}}"#,
    );
    observe(&mut builder, r#"{"type":"reasoning-end","id":"r1"}"#);
    observe(&mut builder, r#"{"type":"text-start","id":"t1"}"#);
    observe(&mut builder, r#"{"type":"text-delta","id":"t1","delta":"visible"}"#);
    observe(&mut builder, r#"{"type":"text-end","id":"t1"}"#);
    observe(
        &mut builder,
        r#"{"type":"tool-call","toolCallId":"q-call","toolName":"read_file","input":{"path":"file"},"providerMetadata":{"vertex":{"thoughtSignature":"signature"}}}"#,
    );
    let calls = vec![ToolCall::local(
        ToolCallId::new("q-call").expect("id"),
        ToolName::new("read_file").expect("name"),
        r#"{"path":"file"}"#.to_owned(),
    )];
    let replay = builder.finish("visible", &calls).expect("finish").expect("replay");
    let parsed: Value = serde_json::from_str(&replay).expect("json");
    let parts = parsed.as_array().expect("array");
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0]["type"], "reasoning");
    assert_eq!(parts[0]["providerOptions"]["openai"]["itemId"], "r-reason");
    assert_eq!(parts[1]["type"], "text");
    assert_eq!(parts[2]["type"], "tool-call");
    assert_eq!(parts[2]["providerOptions"]["vertex"]["thoughtSignature"], "signature");
}
