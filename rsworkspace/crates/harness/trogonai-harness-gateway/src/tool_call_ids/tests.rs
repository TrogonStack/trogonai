use super::*;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        ToolName::new("read").expect("name"),
        "{}".to_owned(),
    )
}

fn route(provider: trogonai_harness_types::ProviderId, model: &str) -> trogonai_harness_types::ProviderSelection {
    trogonai_harness_types::ProviderSelection {
        provider,
        model: trogonai_harness_types::ModelId::new(model).expect("model"),
    }
}

#[test]
fn portable_tool_call_ids_use_an_allocation_free_identity_projection() {
    let calls = [call("call_ABC-123"), call(&"x".repeat(64))];
    let projection = ToolCallProjection::new(&[Message::assistant(None, calls.to_vec())]).expect("projection");
    assert!(projection.owned.is_empty());
    for call in calls {
        assert_eq!(projection.resolve(call.id.as_str()), call.id.as_str());
    }
}

#[test]
fn tool_call_id_projection_ignores_fields_not_serialized_for_a_role() {
    let projection = ToolCallProjection::new(&[Message::user("question")]).expect("projection");
    assert!(projection.owned.is_empty());
}

#[test]
fn tool_call_id_projection_is_deterministic_and_preserves_source_ids() {
    let sources = [
        "functions.read:0",
        "functions/read:0",
        " ",
        "\t\n",
        "é",
        &"x".repeat(65),
        &"x".repeat(256),
    ];
    let calls: Vec<_> = sources.iter().map(|source| call(source)).collect();
    let messages = [Message::assistant(None, calls.clone())];
    let first = ToolCallProjection::new(&messages).expect("first");
    let second = ToolCallProjection::new(&messages).expect("second");
    for (index, source) in sources.iter().enumerate() {
        let id = first.resolve(source);
        assert!(portable(id));
        assert_eq!(id, second.resolve(source));
        assert_eq!(source, &calls[index].id.as_str());
        for prior in &sources[..index] {
            assert_ne!(id, first.resolve(prior));
        }
    }
}

#[test]
fn tool_call_id_projection_avoids_aliases_reserved_by_portable_calls() {
    let source = "functions.read:0";
    let calls = [call(source)];
    let first = ToolCallProjection::new(&[Message::assistant(None, calls.to_vec())]).expect("first");
    let original_alias = first.resolve(source);
    let colliding = [calls[0].clone(), call(original_alias)];
    let second = ToolCallProjection::new(&[Message::assistant(None, colliding.to_vec())]).expect("second");
    assert_eq!(second.resolve(original_alias), original_alias);
    assert_ne!(second.resolve(source), original_alias);
    assert!(portable(second.resolve(source)));
    assert!(matches!(
        ToolCallProjection::new(&[
            Message::assistant(None, calls.to_vec()),
            Message::Assistant {
                content: None,
                tool_calls: colliding[1..].to_vec(),
                provider_replay: Some(trogonai_harness_types::chat::ProviderReplay {
                    source: route(trogonai_harness_types::ProviderId::Gateway, "test"),
                    parts_json: "opaque".to_owned(),
                }),
                standalone_response: false,
            },
        ]),
        Err(ToolCallIdError::ProtectedToolCallId)
    ));
}

#[test]
fn tool_call_id_projection_never_rewrites_protected_identities() {
    let mut call = ToolCall::provider_executed(
        ToolCallId::new("native:0").expect("id"),
        ToolName::new("native").expect("name"),
        "{}".to_owned(),
        "done".to_owned(),
    );
    let native = ToolCallProjection::new(&[Message::assistant(None, vec![call.clone()])]).expect("native");
    assert_eq!(native.resolve(call.id.as_str()), call.id.as_str());
    call.provenance = Provenance::Local;
    let projection = ToolCallProjection::new(&[Message::Assistant {
        content: None,
        tool_calls: vec![call.clone()],
        provider_replay: Some(trogonai_harness_types::chat::ProviderReplay {
            source: route(trogonai_harness_types::ProviderId::Gateway, "test"),
            parts_json: "opaque".to_owned(),
        }),
        standalone_response: false,
    }])
    .expect("projection");
    assert_eq!(projection.resolve(call.id.as_str()), call.id.as_str());
    let native_call = ToolCall::provider_executed(
        call.id.clone(),
        ToolName::new("native").expect("name"),
        "{}".to_owned(),
        "done".to_owned(),
    );
    assert!(matches!(
        ToolCallProjection::new(&[
            Message::assistant(None, vec![call]),
            Message::assistant(None, vec![native_call]),
        ]),
        Err(ToolCallIdError::ProtectedToolCallId)
    ));
}

#[test]
fn phased_replay_with_provider_ids_still_protects_shared_call_ids() {
    for parts_json in [
        r#"[{"type":"message","offset":0,"length":9,"phase":"commentary"},
            {"type":"function_call_id","call_id":"call:0","id":"fc_1"}]"#,
        r#"[{"type":"message","offset":0,"length":9,"phase":"commentary","id":"msg_1"}]"#,
    ] {
        let messages = [
            Message::assistant(None, vec![call("call:0")]),
            Message::Assistant {
                content: Some("Checking.".to_owned()),
                tool_calls: vec![call("call:0")],
                provider_replay: Some(trogonai_harness_types::chat::ProviderReplay {
                    source: route(trogonai_harness_types::ProviderId::Codex, "test"),
                    parts_json: parts_json.to_owned(),
                }),
                standalone_response: false,
            },
        ];
        assert!(matches!(
            ToolCallProjection::new(&messages),
            Err(ToolCallIdError::ProtectedToolCallId)
        ));
    }
}

#[test]
fn tool_call_id_projection_reuses_aliases_across_settled_steps() {
    let call = call("call:0");
    let messages = [
        Message::assistant(None, vec![call.clone()]),
        Message::tool_result(
            call.id.clone(),
            ToolName::new("read").expect("name"),
            "one",
            trogonai_harness_types::ToolStatus::Success,
        ),
        Message::assistant(None, vec![call.clone()]),
        Message::tool_result(
            call.id.clone(),
            ToolName::new("read").expect("name"),
            "two",
            trogonai_harness_types::ToolStatus::Success,
        ),
    ];
    let projection = ToolCallProjection::new(&messages).expect("projection");
    assert_eq!(projection.owned.len(), 1);
    for message in &messages {
        let id = message
            .tool_call_id()
            .map(ToolCallId::as_str)
            .or_else(|| message.tool_calls().first().map(|call| call.id.as_str()))
            .expect("id");
        assert_eq!(projection.owned[0], projection.resolve(id));
    }
}

#[test]
fn tool_call_id_projection_rejects_unpaired_nonportable_result_ids() {
    assert!(matches!(
        ToolCallProjection::new(&[Message::tool_result(
            ToolCallId::new("missing:0").expect("id"),
            ToolName::new("read").expect("name"),
            "x",
            trogonai_harness_types::ToolStatus::Success,
        )]),
        Err(ToolCallIdError::InvalidToolCallId)
    ));
}
