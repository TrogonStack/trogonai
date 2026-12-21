use crate::conversation_history::ConversationHistoryReader;
use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep, UserTurn};
use trogonai_harness_types::external_observation::{ExternalObservation, PersistedExternalObservation};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::id::{ToolCallId, ToolName};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::PersistedToolResult;
use trogonai_harness_types::tool_image::ToolImage;
use trogonai_harness_types::{ContentHash, OperationId, TurnOperation};
use trogonai_harness_types::{ToolOutputFragment, ToolStructuredContent};

use super::*;

#[test]
fn cancellation_provenance_preserves_ordinary_frame_bytes() {
    let encoded = encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq: 1,
        timestamp_ms: 1,
        event: ConversationEvent::Interrupted(ConversationInterruption {
            definition: None,
            reason: InterruptedTerminalReason::Cancelled,
            partial_text: None,
            command_replay_ref: None,
            command_replay_bytes: None,
            command_artifact_ref: None,
            files: Vec::new(),
            turn_summary: None,
            cancellation_origin: CancellationOrigin::Turn,
        }),
    })
    .expect("a frame");
    assert_eq!(
        encoded,
        concat!(
            r#"{"schema_version":2,"seq":1,"timestamp_ms":1,"event":{"#,
            r#""interrupted":{"reason":"cancelled","partial_text":null,"#,
            r#""command_replay_ref":null,"command_replay_bytes":null,"#,
            r#""command_artifact_ref":null,"files":[],"turn_summary":null}}}"#,
            "\n"
        )
    );
}

#[test]
fn a_user_frame_keeps_what_identifies_each_attached_image() {
    let image = ImageAttachment {
        id: 3,
        path: "/home/me/shot.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("images/image-3-0123456789abcdef.bin".to_owned()),
        snapshot_sha256: Some("a".repeat(64)),
    };
    let envelope = ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq: 1,
        timestamp_ms: 1,
        event: ConversationEvent::User(ConversationUser {
            text: "look".to_owned(),
            images: vec![image.clone()],
            work_id: None,
            message_id: None,
            operations: Vec::new(),
        }),
    };
    let encoded = encode_conversation_frame(&envelope).expect("a frame");
    let ConversationEvent::User(decoded) = decode_conversation_envelope(&encoded).expect("it decodes").event else {
        panic!("a user frame decodes to a user event");
    };
    assert_eq!(decoded.images, vec![image]);
}

#[test]
fn a_user_frame_keeps_the_id_its_message_was_accepted_under() {
    let envelope = |message_id: Option<&str>| ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq: 1,
        timestamp_ms: 1,
        event: ConversationEvent::User(ConversationUser {
            text: "look".to_owned(),
            images: Vec::new(),
            work_id: None,
            message_id: message_id.map(str::to_owned),
            operations: Vec::new(),
        }),
    };
    let named = encode_conversation_frame(&envelope(Some("m1"))).expect("a frame");
    let ConversationEvent::User(decoded) = decode_conversation_envelope(&named).expect("it decodes").event else {
        panic!("a user frame decodes to a user event");
    };
    assert_eq!(decoded.message_id.as_deref(), Some("m1"));

    let unnamed = encode_conversation_frame(&envelope(None)).expect("a frame");
    assert!(
        !unnamed.contains("message_id"),
        "a frame without an id is written as it always was: {unnamed}"
    );
}

#[test]
fn a_user_frame_keeps_the_prompts_a_client_named() {
    let envelope = |operations: Vec<TurnOperation>| ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq: 1,
        timestamp_ms: 1,
        event: ConversationEvent::User(ConversationUser {
            text: "look".to_owned(),
            images: Vec::new(),
            work_id: None,
            message_id: None,
            operations,
        }),
    };
    let operations = vec![TurnOperation {
        id: OperationId::new("op-1").expect("an id"),
        fingerprint: ContentHash::of(b"look"),
        answer: Some(serde_json::json!({"stopReason": "end_turn"})),
    }];
    let named = encode_conversation_frame(&envelope(operations.clone())).expect("a frame");
    let ConversationEvent::User(decoded) = decode_conversation_envelope(&named).expect("it decodes").event else {
        panic!("a user frame decodes to a user event");
    };
    assert_eq!(decoded.operations, operations);

    let unnamed = encode_conversation_frame(&envelope(Vec::new())).expect("a frame");
    assert!(!unnamed.contains("operations"), "{unnamed}");
    let broken = named.replace("\"op-1\"", "\"\"");
    assert!(decode_conversation_envelope(&broken).is_err(), "{broken}");
}

#[test]
fn a_user_frame_written_without_image_identity_still_decodes() {
    let line = concat!(
        r#"{"schema_version":2,"seq":1,"timestamp_ms":1,"event":{"user":{"text":"look","#,
        r#""images":[{"path":"images/shot.png","media_type":"image/png"}],"work_id":null}}}"#,
        "\n"
    );
    let ConversationEvent::User(decoded) = decode_conversation_envelope(line).expect("it decodes").event else {
        panic!("a user frame decodes to a user event");
    };
    assert_eq!(decoded.images[0].id, 0);
    assert!(decoded.images[0].snapshot_path.is_none());
}

#[test]
fn a_tool_result_frame_round_trips() {
    let envelope = ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq: 7,
        timestamp_ms: 42,
        event: ConversationEvent::ToolResult(Box::new(ConversationToolResult {
            call_id: "call-shell".to_owned(),
            tool_name: "shell".to_owned(),
            status: PersistedToolStatus::Success,
            artifact_ref: "sha256:abcdef".to_owned(),
            tool_image_handle: None,
            output_fragments: vec![ToolOutputFragment::Json(
                ToolStructuredContent::parse(r#"{"rows":[1,2]}"#).expect("a JSON value"),
            )],
            output_bytes: None,
            stored_bytes: 4096,
            completeness: ArtifactCompleteness::Partial,
            preview: Some("bounded preview".to_owned()),
            provider_native: false,
            review_feedback: false,
            created_at_ms: 0,
            permission_feedback: Vec::new(),
            committed_file_presentation: None,
            command_replay_ref: None,
            command_replay_bytes: None,
            command_process_presentation: None,
            terminal_action_presentation: None,
        })),
    };
    let encoded = encode_conversation_frame(&envelope).expect("a frame");
    assert!(encoded.ends_with('\n'));
    assert!(!encoded.contains("full result bytes"));
    let decoded = decode_conversation_envelope(&encoded).expect("a frame");
    assert_eq!(decoded.seq, 7);
    assert_eq!(decoded.timestamp_ms, 42);
    let ConversationEvent::ToolResult(result) = decoded.event else {
        panic!("expected a tool result");
    };
    assert_eq!(result.call_id, "call-shell");
    assert_eq!(result.completeness, ArtifactCompleteness::Partial);
    assert_eq!(result.preview.as_deref(), Some("bounded preview"));
    assert!(matches!(
        &result.output_fragments[0],
        ToolOutputFragment::Json(value) if value.value()["rows"][1] == 2
    ));
}

#[test]
fn a_tool_result_keeps_how_its_command_and_terminal_action_ended() {
    let result = ConversationToolResult {
        call_id: "call-shell".to_owned(),
        tool_name: "shell".to_owned(),
        status: PersistedToolStatus::Success,
        artifact_ref: "sha256:abcdef".to_owned(),
        tool_image_handle: None,
        output_fragments: Vec::new(),
        output_bytes: None,
        stored_bytes: 8,
        completeness: ArtifactCompleteness::Complete,
        preview: None,
        provider_native: false,
        review_feedback: false,
        created_at_ms: 0,
        permission_feedback: Vec::new(),
        committed_file_presentation: None,
        command_replay_ref: None,
        command_replay_bytes: None,
        command_process_presentation: Some(CommandProcessOutcome::Exited { code: 37 }),
        terminal_action_presentation: Some(TerminalActionPresentation::Returned(
            trogonai_harness_types::TerminalReturnPresentation::Started,
        )),
    };
    let encoded = encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq: 1,
        timestamp_ms: 1,
        event: ConversationEvent::ToolResult(Box::new(result.clone())),
    })
    .expect("a frame");

    let decoded = decode_conversation_envelope(&encoded).expect("a frame");

    assert_eq!(decoded.event, ConversationEvent::ToolResult(Box::new(result)));
}

#[test]
fn history_turn_projects_to_flat_conversation_events_with_artifact_references() {
    let images = vec![ToolImage {
        data: "image bytes".to_owned(),
        mime_type: "image/png".to_owned(),
    }];
    let call = ToolCall::local(
        ToolCallId::new("call-shell").expect("id"),
        ToolName::new("shell").expect("name"),
        "{\"command\":\"printf done\"}".to_owned(),
    );
    let result = PersistedToolResult::new(
        ToolCallId::new("call-shell").expect("id"),
        ToolName::new("shell").expect("name"),
        PersistedToolStatus::Success,
        "done",
    )
    .remembering(
        ToolResultMemory::inline(4, 4, false)
            .stored("result-shell.txt".to_owned(), "done".to_owned())
            .carrying(images)
            .saving_images("image-result-shell.txt".to_owned()),
    );
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("Run the command."),
        assistant: "It completed.".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![ToolExecutionStep {
                assistant: Some("I will run it.".to_owned()),
                tool_calls: vec![call],
                tool_results: vec![result.clone()],
                provider_replay: None,
            }],
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }));
    let mut events = Vec::new();
    append_history_turn_conversation_events(&mut events, &turn).expect("events");
    assert_eq!(events.len(), 6);
    let ConversationEvent::ToolResult(tool_result) = &events[3] else {
        panic!("expected a tool result");
    };
    assert_eq!(tool_result.artifact_ref, "result-shell.txt");
    assert_eq!(tool_result.tool_image_handle.as_deref(), Some("image-result-shell.txt"));
    let encoded = encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq: 4,
        timestamp_ms: 1,
        event: events[3].clone(),
    })
    .expect("a frame");
    assert!(!encoded.contains("image bytes"));
    let mut broken = turn.clone();
    if let HistoryTurn::Assistant(assistant) = &mut broken {
        assistant.execution.tool_steps[0].tool_results[0] = PersistedToolResult::new(
            ToolCallId::new("call-shell").expect("id"),
            ToolName::new("shell").expect("name"),
            PersistedToolStatus::Success,
            "done",
        )
        .remembering(ToolResultMemory::inline(4, 4, false).carrying(vec![ToolImage {
            data: "image bytes".to_owned(),
            mime_type: "image/png".to_owned(),
        }]));
    }
    assert_eq!(
        append_history_turn_conversation_events(&mut Vec::new(), &broken),
        Err(ConversationEventError::ArtifactRequired)
    );
}

#[test]
fn review_feedback_conversation_metadata_rejects_invalid_provenance() {
    for (status, native, marker) in [
        ("success", "false", "true"),
        ("failure", "true", "true"),
        ("failure", "false", "null"),
        ("failure", "false", "1"),
        ("failure", "false", "\"true\""),
        ("failure", "false", "true,\"unknown_feedback\":true"),
    ] {
        let frame = format!(
            "{{\"schema_version\":2,\"seq\":1,\"timestamp_ms\":1,\"event\":{{\"tool_result\":{{\"call_id\":\"call-review\",\"tool_name\":\"shell\",\"status\":\"{status}\",\"artifact_ref\":\"result.txt\",\"stored_bytes\":0,\"completeness\":\"complete\",\"provider_native\":{native},\"review_feedback\":{marker}}}}}}}\n"
        );
        let decoded = decode_conversation_envelope(&frame);
        assert!(
            matches!(
                decoded,
                Err(ConversationEventError::InvalidFrame | ConversationEventError::InvalidEvent(_))
            ),
            "unexpected decode outcome: {decoded:?}"
        );
    }
    for native in [false, true] {
        assert_eq!(
            encode_conversation_frame(&ConversationEnvelope {
                compatibility_usage_totals: None,
                schema_version: CONVERSATION_SCHEMA_VERSION,
                seq: 1,
                timestamp_ms: 1,
                event: ConversationEvent::ToolResult(Box::new(ConversationToolResult {
                    call_id: "call-review".to_owned(),
                    tool_name: "shell".to_owned(),
                    status: if native {
                        PersistedToolStatus::Failure
                    } else {
                        PersistedToolStatus::Success
                    },
                    artifact_ref: "result.txt".to_owned(),
                    tool_image_handle: None,
                    output_fragments: Vec::new(),
                    output_bytes: None,
                    stored_bytes: 0,
                    completeness: ArtifactCompleteness::Complete,
                    preview: None,
                    provider_native: native,
                    review_feedback: true,
                    created_at_ms: 0,
                    permission_feedback: Vec::new(),
                    committed_file_presentation: None,
                    command_replay_ref: None,
                    command_replay_bytes: None,
                    command_process_presentation: None,
                    terminal_action_presentation: None,
                })),
            }),
            Err(ConversationEventError::InvalidEvent("tool-result-review-feedback"))
        );
    }
}

#[test]
fn review_feedback_conversation_metadata_defaults_old_records_and_omits_false() {
    for version in [1_u8, 2] {
        let frame = format!(
            "{{\"schema_version\":{version},\"seq\":1,\"timestamp_ms\":1,\"event\":{{\"tool_result\":{{\"call_id\":\"call-review\",\"tool_name\":\"shell\",\"status\":\"failure\",\"artifact_ref\":\"result.txt\",\"stored_bytes\":0,\"completeness\":\"complete\",\"preview\":\"Security review held this action.\"}}}}}}\n"
        );
        let decoded = decode_conversation_envelope(&frame).expect("a legacy frame");
        let ConversationEvent::ToolResult(ref result) = decoded.event else {
            panic!("expected a tool result");
        };
        assert!(!result.review_feedback);
        let encoded = encode_conversation_frame(&ConversationEnvelope {
            compatibility_usage_totals: None,
            schema_version: CONVERSATION_SCHEMA_VERSION,
            seq: decoded.seq,
            timestamp_ms: decoded.timestamp_ms,
            event: decoded.event.clone(),
        })
        .expect("a frame");
        assert!(!encoded.contains("review_feedback"));
        assert_eq!(result.preview.as_deref(), Some("Security review held this action."));
    }
}

/// `assistant_json` always inserts `provider_replay`, as a value or an
/// explicit JSON null, so a schema 1 frame with no replay reads that null
/// on disk. Before this guard was switched to a null-collapsing match, the
/// bare `.get(...).is_some()` in `parse_assistant` treated the null as
/// present and rejected the frame, disagreeing with the very next match
/// arm three lines below it, which already read the null as absent.
#[test]
fn a_schema_one_assistant_frame_with_an_explicit_null_provider_replay_decodes() {
    let frame = concat!(
        r#"{"schema_version":1,"seq":1,"timestamp_ms":10,"event":{"#,
        r#""assistant":{"text":"no replay here","provider_replay":null}}}"#,
        "\n"
    );
    let decoded = decode_conversation_envelope(frame).expect("a frame with no replay");
    let ConversationEvent::Assistant(ref assistant) = decoded.event else {
        panic!("expected an assistant event");
    };
    assert_eq!(assistant.provider_replay, None);
}

/// Schema 1 predates `provider_replay`, so a frame that carries a real
/// replay object under schema 1 is still refused; only the explicit-null
/// case above was ever misread as present.
#[test]
fn a_schema_one_assistant_frame_with_a_real_provider_replay_is_refused() {
    let frame = concat!(
        r#"{"schema_version":1,"seq":1,"timestamp_ms":10,"event":{"#,
        r#""assistant":{"text":"has a replay","provider_replay":"#,
        r#"{"source":{"model":"gpt-5"},"parts_json":"[]"}}}}"#,
        "\n"
    );
    assert_eq!(
        decode_conversation_envelope(frame),
        Err(ConversationEventError::InvalidFrame)
    );
}

#[test]
fn legacy_batches_remain_readable_but_cannot_mix_with_singular_data() {
    let datum = ExternalObservation {
        producer: "producer".into(),
        subscription: "watch".into(),
        generation: 1,
        delivery: "delivery".into(),
        position: 1,
        text: "data".into(),
    };
    let legacy = ConversationEvent::ExternalObservations(vec![PersistedExternalObservation {
        observation: datum.clone(),
        after_tool_steps: 0,
    }]);
    let singular = ConversationEvent::ExternalObservation(datum);
    let user = ConversationEvent::User(ConversationUser {
        text: "inspect".into(),
        images: vec![],
        work_id: None,
        message_id: None,
        operations: Vec::new(),
    });
    let complete = ConversationEvent::TurnCompleted(ConversationTurnCompleted {
        definition: None,
        files: vec![],
        turn_summary: None,
    });
    let encode = |events: Vec<ConversationEvent>| {
        events
            .into_iter()
            .enumerate()
            .map(|(index, event)| {
                encode_conversation_frame(&ConversationEnvelope {
                    schema_version: conversation_event_schema(&event),
                    seq: index as u64 + 1,
                    timestamp_ms: 0,
                    event,
                    compatibility_usage_totals: None,
                })
                .unwrap()
            })
            .collect::<String>()
    };
    let wire = encode(vec![user.clone(), legacy.clone(), complete.clone()]);
    let turn = ConversationHistoryReader::over(wire).next().unwrap().unwrap();
    assert_eq!(turn.execution().unwrap().external_observations.len(), 1);
    let plural_at_four = encode(vec![ConversationEvent::ExternalObservations(
        turn.execution().unwrap().external_observations.clone(),
    )]);
    let mut plural_wire: serde_json::Value = serde_json::from_str(plural_at_four.lines().next().unwrap()).unwrap();
    assert_eq!(plural_wire["schema_version"], 3);
    plural_wire["schema_version"] = 4.into();
    assert!(decode_conversation_envelope(&format!("{plural_wire}\n")).is_err());
    let singular_at_three = encode(vec![ConversationEvent::ExternalObservation(
        turn.execution().unwrap().external_observations[0].observation.clone(),
    )]);
    let mut singular_wire: serde_json::Value = serde_json::from_str(singular_at_three.lines().next().unwrap()).unwrap();
    assert_eq!(singular_wire["schema_version"], 4);
    singular_wire["schema_version"] = 3.into();
    assert!(decode_conversation_envelope(&format!("{singular_wire}\n")).is_err());
    for data in [
        vec![legacy.clone(), singular.clone()],
        vec![singular.clone(), legacy],
        vec![singular.clone(), singular.clone()],
    ] {
        let wire = encode([vec![user.clone()], data, vec![complete.clone()]].concat());
        assert!(ConversationHistoryReader::over(wire).next().is_err());
    }
    for (event, accepted) in [
        (singular, 4),
        (
            ConversationEvent::ExternalObservations(turn.execution().unwrap().external_observations.clone()),
            3,
        ),
    ] {
        for version in 1..=5 {
            let envelope = ConversationEnvelope {
                schema_version: version,
                seq: 1,
                timestamp_ms: 0,
                event: event.clone(),
                compatibility_usage_totals: None,
            };
            assert_eq!(encode_conversation_frame(&envelope).is_ok(), version == accepted);
            let wire = format!("{}\n", serde_json::Value::Object(envelope_json(&envelope)));
            assert_eq!(decode_conversation_envelope(&wire).is_ok(), version == accepted);
            assert_eq!(
                crate::conversation_frame::decode_conversation_frame(&wire).is_ok(),
                version == accepted
            );
        }
    }
}

#[test]
fn a_turn_read_back_from_its_frames_still_names_the_definition_it_ran_under() {
    let definition = ContentHash::of(b"the shipped definition");
    let mut answered = AssistantHistoryTurn::new(UserTurn::new("hello"), "answered");
    answered.definition = Some(definition);
    let mut stopped = trogonai_harness_types::history::InterruptedHistoryTurn::cancelled(UserTurn::new("stop"));
    stopped.definition = Some(definition);
    for turn in [HistoryTurn::from(answered), HistoryTurn::Interrupted(Box::new(stopped))] {
        let mut events = Vec::new();
        append_history_turn_conversation_events(&mut events, &turn).expect("events");
        let wire = events
            .into_iter()
            .enumerate()
            .map(|(index, event)| {
                encode_conversation_frame(&ConversationEnvelope {
                    schema_version: conversation_event_schema(&event),
                    seq: index as u64 + 1,
                    timestamp_ms: 0,
                    event,
                    compatibility_usage_totals: None,
                })
                .expect("a frame")
            })
            .collect::<String>();
        assert!(wire.contains(&format!("\"definition\":\"{definition}\"")), "{wire}");
        let read_back = ConversationHistoryReader::over(wire)
            .next()
            .expect("a readable log")
            .expect("one turn");
        assert_eq!(read_back.definition(), Some(definition));
    }
}
