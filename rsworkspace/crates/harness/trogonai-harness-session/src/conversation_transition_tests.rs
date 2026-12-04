use super::*;

fn checkpoint_frame(seq: u64, covers_through_seq: u64) -> ConversationTransitionEnvelope {
    ConversationTransitionEnvelope {
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq,
        timestamp_ms: 10,
        event: ConversationTransitionEvent::ContextCheckpoint { covers_through_seq },
    }
}

fn tool_result_frame(seq: u64, call_id: &str, tool_name: &str) -> ConversationTransitionEnvelope {
    ConversationTransitionEnvelope {
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq,
        timestamp_ms: 10,
        event: ConversationTransitionEvent::ToolResult {
            call_id: call_id.to_owned(),
            tool_name: tool_name.to_owned(),
        },
    }
}

#[test]
fn conversation_transition_validates_sequence_tool_identity_and_checkpoint_safety() {
    validate_conversation_transition(&ConversationStateView::default(), &checkpoint_frame(1, 0))
        .expect("first checkpoint");

    let pending = vec![PendingToolCall {
        call_id: "call-shell".to_owned(),
        tool_name: "shell".to_owned(),
        seq: 2,
    }];
    let state = ConversationStateView {
        last_seq: 2,
        latest_checkpoint_coverage: 0,
        pending_tool_calls: pending.clone(),
    };
    validate_conversation_transition(&state, &tool_result_frame(3, "call-shell", "shell"))
        .expect("matching tool result");

    assert_eq!(
        validate_conversation_transition(
            &ConversationStateView {
                last_seq: 2,
                ..ConversationStateView::default()
            },
            &tool_result_frame(3, "missing", "shell"),
        ),
        Err(ConversationTransitionError::OrphanToolResult)
    );

    assert_eq!(
        validate_conversation_transition(&state, &checkpoint_frame(3, 2),),
        Err(ConversationTransitionError::UnresolvedToolCall)
    );

    assert_eq!(
        validate_conversation_transition(
            &state,
            &ConversationTransitionEnvelope {
                schema_version: CONVERSATION_SCHEMA_VERSION,
                seq: 3,
                timestamp_ms: 10,
                event: ConversationTransitionEvent::TurnCompleted,
            },
        ),
        Err(ConversationTransitionError::UnresolvedToolCall)
    );

    validate_conversation_transition(&state, &checkpoint_frame(3, 1)).expect("checkpoint before pending call");

    let checkpointed = ConversationStateView {
        last_seq: 3,
        latest_checkpoint_coverage: 1,
        pending_tool_calls: pending,
    };
    validate_conversation_transition(&checkpointed, &checkpoint_frame(4, 1)).expect("same checkpoint coverage");

    assert_eq!(
        validate_conversation_transition(&checkpointed, &checkpoint_frame(4, 0),),
        Err(ConversationTransitionError::InvalidCheckpointCoverage)
    );
    assert_eq!(
        validate_conversation_transition(&checkpointed, &checkpoint_frame(4, 4),),
        Err(ConversationTransitionError::InvalidCheckpointCoverage)
    );
    assert_eq!(
        validate_conversation_transition(
            &state,
            &ConversationTransitionEnvelope {
                schema_version: CONVERSATION_SCHEMA_VERSION,
                seq: 4,
                timestamp_ms: 10,
                event: ConversationTransitionEvent::Assistant,
            },
        ),
        Err(ConversationTransitionError::OutOfOrderConversationEvent)
    );
}

#[test]
fn a_transition_line_reuses_frame_shape_validation() {
    let line = concat!(
        r#"{"schema_version":2,"seq":1,"timestamp_ms":10,"event":{"#,
        r#""context_checkpoint":{"covers_through_seq":0,"summary":"first-turn checkpoint"}}}"#,
        "\n"
    );
    validate_conversation_transition_line(&ConversationStateView::default(), line).expect("valid line");
}
