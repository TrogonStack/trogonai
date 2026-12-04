use std::sync::Arc;

use trogonai_harness_host::trace::{CapturingTraceSink, Tracer};
use trogonai_harness_types::completion::{ProviderFailureCause, ToolAdmission};

use super::*;
use trogonai_harness_types::service_tier::ServedServiceTier;

const GENERATION: &str = "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV";

#[test]
fn a_streamed_tool_call_is_labelled_from_its_first_string_argument() {
    assert_eq!(
        super::first_json_string_value(r#"{"path": "src/main.rs""#),
        Some("src/main.rs"),
    );
    assert_eq!(
        super::first_json_string_value(r#"{"query":"a \"quoted\" phrase"}"#),
        Some(r#"a \"quoted\" phrase"#),
    );
    assert_eq!(super::first_json_string_value(r#"{"path"#), None);
    assert_eq!(super::first_json_string_value(r#"{"count": 12}"#), None);
    assert_eq!(super::first_json_string_value(r#"{"path": "unterminated"#), None);
}

/// Runs a whole body through a watched decoder and returns what it wrote.
fn watched(body: &str) -> Vec<String> {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    let mut decoder = StreamDecoder::new().observed_by(StreamDiagnostics::new().with_tracer(tracer));
    if decoder.push(body.as_bytes()).is_ok() {
        let _ = decoder.end();
    }
    sink.lines()
}

/// Whether any line the decoder wrote holds `needle`.
fn wrote(lines: &[String], needle: &str) -> bool {
    lines.iter().any(|line| line.contains(needle))
}

/// Runs a whole body through a decoder and returns everything it emitted.
fn decode(body: &str) -> Result<Vec<StreamEvent>, ProviderError> {
    let mut decoder = StreamDecoder::new();
    let mut events = decoder.push(body.as_bytes())?;
    events.extend(decoder.end()?);
    Ok(events)
}

/// The completion the stream settled on, which is always its last event.
fn settled(body: &str) -> ProviderCompletion {
    match decode(body).expect("a well-formed stream").pop() {
        Some(StreamEvent::Finished(completion)) => *completion,
        other => panic!("a stream must end with its completion, got {other:?}"),
    }
}

/// The completion a decoder holding at most `bytes` of text settles on.
fn settled_within(bytes: usize, body: &str) -> ProviderCompletion {
    let mut decoder = StreamDecoder::new().capturing_at_most(bytes);
    let mut events = decoder.push(body.as_bytes()).expect("a well-formed stream");
    events.extend(decoder.end().expect("a well-formed stream"));
    match events.pop() {
        Some(StreamEvent::Finished(completion)) => *completion,
        other => panic!("a stream must end with its completion, got {other:?}"),
    }
}

#[test]
fn a_turn_that_said_more_than_trogonai_will_hold_is_remembered_up_to_the_ceiling() {
    let completion = settled_within(
        6,
        concat!(
            "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"abcd\"}\n\n",
            "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"efgh\"}\n\n",
            "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"ijkl\"}\n\n",
            "data: [DONE]\n\n",
        ),
    );

    assert_eq!(completion.content.as_deref(), Some("abcdef"));
}

#[test]
fn every_word_the_turn_said_is_still_handed_on_after_the_ceiling_is_reached() {
    let mut decoder = StreamDecoder::new().capturing_at_most(2);
    let events = decoder
        .push(
            concat!(
                "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"abcd\"}\n\n",
                "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"efgh\"}\n\n",
            )
            .as_bytes(),
        )
        .expect("a well-formed stream");

    assert_eq!(
        events,
        vec![
            StreamEvent::Content("abcd".to_owned()),
            StreamEvent::Content("efgh".to_owned()),
        ]
    );
}

#[test]
fn a_ceiling_that_falls_inside_a_character_keeps_the_characters_before_it() {
    let completion = settled_within(
        4,
        concat!(
            "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a\\u00e9\\u00e9\"}\n\n",
            "data: [DONE]\n\n",
        ),
    );

    assert_eq!(completion.content.as_deref(), Some("a\u{e9}"));
}

#[test]
fn a_decoder_with_no_ceiling_remembers_everything_the_turn_said() {
    let completion = settled(concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"abcd\"}\n\n",
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"efgh\"}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(completion.content.as_deref(), Some("abcdefgh"));
}

#[test]
fn a_decoder_nobody_is_watching_writes_nothing_down() {
    let events = decode("data: {\"type\":\"text-delta\",\"delta\":\"hi\"}\n\n").expect("a well-formed stream");
    assert!(matches!(events.first(), Some(StreamEvent::Content(_))));
}

#[test]
fn every_event_that_arrives_is_written_down_by_its_type_and_its_size() {
    let lines = watched(concat!(
        "data: {\"type\":\"text-delta\",\"delta\":\"hi\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    ));

    assert!(wrote(&lines, "[sse] event type=text-delta bytes=34"));
    assert!(wrote(&lines, "[sse] event type=finish bytes="));
}

#[test]
fn an_event_nobody_can_parse_is_written_down_by_the_size_of_what_was_unreadable() {
    let lines = watched("data: {not json\n\n");

    assert!(wrote(&lines, "[sse] event type=invalid bytes=9 preview=<invalid-json>"));
}

#[test]
fn a_stream_that_ended_the_way_it_said_it_would_says_so_once() {
    let lines = watched("data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n");

    assert!(wrote(&lines, "termination cause=valid_finish finish_reason=stop"));
    assert!(!wrote(&lines, "cause=eof_without_finish"));
}

#[test]
fn a_stream_that_stopped_before_it_finished_is_told_apart_from_one_that_finished() {
    assert!(wrote(
        &watched("data: {\"type\":\"text-delta\",\"delta\":\"hi\"}\n\n"),
        "termination cause=eof_without_finish finish_reason=(none)"
    ));
    assert!(wrote(
        &watched("data: {\"type\":\"text-delta\",\"delta\":\"hi\"}\n\ndata: [DONE]\n\n"),
        "termination cause=done_without_finish finish_reason=(none)"
    ));
}

#[test]
fn a_finish_nobody_can_read_is_written_down_before_the_turn_is_refused() {
    assert!(wrote(
        &watched("data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"whenever\"}}\n\n"),
        "termination cause=invalid_finish finish_reason=(none)"
    ));
}

#[test]
fn a_tool_input_that_opened_without_saying_which_one_is_written_down() {
    assert!(wrote(
        &watched("data: {\"type\":\"tool-input-start\",\"toolName\":\"read_file\"}\n\n"),
        "event=stream_state_anomaly reason=invalid_start"
    ));
}

#[test]
fn a_tool_input_opened_twice_under_two_names_is_told_from_one_opened_twice_under_one() {
    let conflicting = watched(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"a\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-start\",\"id\":\"a\",\"toolName\":\"write_file\"}\n\n",
    ));
    assert!(wrote(
        &conflicting,
        "event=stream_state_anomaly reason=conflicting_start"
    ));

    let repeated = watched(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"a\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-start\",\"id\":\"a\",\"toolName\":\"read_file\"}\n\n",
    ));
    assert!(
        !wrote(&repeated, "event=stream_state_anomaly"),
        "an input opened twice the same way says nothing new about the stream"
    );
}

#[test]
fn a_tool_input_reopened_after_it_closed_is_written_down_as_late() {
    assert!(wrote(
        &watched(concat!(
            "data: {\"type\":\"tool-input-start\",\"id\":\"a\",\"toolName\":\"read_file\"}\n\n",
            "data: {\"type\":\"tool-input-end\",\"id\":\"a\"}\n\n",
            "data: {\"type\":\"tool-input-start\",\"id\":\"a\",\"toolName\":\"read_file\"}\n\n",
        )),
        "event=stream_state_anomaly reason=late_start"
    ));
}

#[test]
fn arguments_for_a_call_that_never_opened_are_written_down_as_unmatched() {
    assert!(wrote(
        &watched("data: {\"type\":\"tool-input-delta\",\"id\":\"a\",\"delta\":\"{}\"}\n\n"),
        "event=stream_state_anomaly reason=unmatched_or_late_delta"
    ));
    assert!(wrote(
        &watched("data: {\"type\":\"tool-input-end\",\"id\":\"a\"}\n\n"),
        "event=stream_state_anomaly reason=unmatched_or_duplicate_end"
    ));
}

#[test]
fn arguments_that_arrive_with_no_call_named_are_written_down_before_the_field_is_missed() {
    assert!(wrote(
        &watched("data: {\"type\":\"tool-input-delta\",\"delta\":\"{}\"}\n\n"),
        "event=stream_state_anomaly reason=unmatched_or_late_delta"
    ));
}

#[test]
fn a_call_closed_twice_is_written_down_the_second_time() {
    let lines = watched(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"a\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"a\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"a\"}\n\n",
    ));

    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("reason=unmatched_or_duplicate_end"))
            .count(),
        1
    );
}

#[test]
fn a_turn_arrives_as_text_and_ends_where_the_provider_says_it_did() {
    let completion = settled(concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"Hola\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"length\"}}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(completion.content.as_deref(), Some("Hola"));
    assert_eq!(completion.finish_reason, Some(FinishReason::Length));
}

#[test]
fn a_provider_that_keeps_talking_after_finishing_is_not_heard() {
    let completion = settled(concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"answer\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: {\"type\":\"text-delta\",\"id\":\"t2\",\"delta\":\"late\"}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(completion.content.as_deref(), Some("answer"));
    assert_eq!(completion.finish_reason, Some(FinishReason::Stop));
}

#[test]
fn the_done_sentinel_ends_a_turn_that_never_said_why() {
    let completion = settled(concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"partial\"}\n\n",
        "data: [DONE]\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    ));

    assert_eq!(completion.content.as_deref(), Some("partial"));
    assert_eq!(completion.finish_reason, None);
}

#[test]
fn a_body_that_ends_without_a_sentinel_still_settles_the_turn() {
    let completion = settled("data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"cut\"}\n");

    assert_eq!(completion.content.as_deref(), Some("cut"));
    assert_eq!(completion.finish_reason, None);
}

#[test]
fn a_finish_reason_trogonai_does_not_know_is_not_guessed_at() {
    for body in [
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"future-reason\"}}\n\n",
        "data: {\"type\":\"finish\"}\n\n",
    ] {
        assert!(
            matches!(decode(body), Err(ProviderError::Malformed(_))),
            "{body} should not settle a turn",
        );
    }
}

#[test]
fn a_tool_call_is_assembled_from_the_pieces_it_streamed_in() {
    let events = decode(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"read_file\",\"input\":{\"path\":\"a.rs\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ))
    .expect("a well-formed stream");

    assert_eq!(
        events[0],
        StreamEvent::ToolCallStarted {
            id: ToolCallId::new("c1").unwrap(),
            name: ToolName::new("read_file").unwrap(),
        }
    );
    assert_eq!(
        events[1],
        StreamEvent::ToolArguments {
            id: ToolCallId::new("c1").unwrap(),
            chunk: r#"{"path":"a.rs"}"#.to_owned(),
        }
    );
    let StreamEvent::Finished(completion) = &events[2] else {
        panic!("the turn should have settled");
    };
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].name.as_str(), "read_file");
    assert_eq!(completion.tool_calls[0].arguments_json, r#"{"path":"a.rs"}"#);
    assert_eq!(completion.provider_result_fault, None);
}

#[test]
fn arguments_that_only_streamed_in_still_finish_the_call() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].name.as_str(), "read_file");
    assert_eq!(completion.tool_calls[0].arguments_json, r#"{"path":"a.rs"}"#);
}

#[test]
fn a_call_the_stream_never_finished_arguing_is_marked_rather_than_run() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"path\\\":\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(
        completion.provider_result_fault,
        Some(ProviderResultFault::IncompleteStreamedInput)
    );
}

#[test]
fn a_call_without_a_usable_identity_taints_the_whole_completion() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolName\":\"read_file\",\"input\":{}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert!(completion.tool_calls.is_empty());
    assert_eq!(
        completion.provider_result_fault,
        Some(ProviderResultFault::Identity(ToolIdentityFault::Absent))
    );
}

#[test]
fn two_names_for_one_call_is_a_payload_trogonai_will_not_reconcile() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"write_file\",\"input\":{}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(
        completion.provider_result_fault,
        Some(ProviderResultFault::ConflictingToolName)
    );
}

#[test]
fn a_call_closed_under_a_new_id_is_still_the_call_that_was_announced() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"provisional\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"provisional\",\"delta\":\"{\\\"path\\\":\\\"README.md\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"provisional\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"final\",\"toolName\":\"read_file\",\"input\":{\"path\":\"README.md\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].id.as_str(), "final");
    assert_eq!(
        completion.tool_calls[0].provisional_id.as_ref().map(ToolCallId::as_str),
        Some("provisional"),
    );
    assert_eq!(completion.provider_result_fault, None);
}

#[test]
fn a_call_that_kept_its_id_was_never_announced_as_anything_else() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"read_file\",\"input\":{}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].provisional_id, None);
}

#[test]
fn interleaved_renamed_calls_each_find_the_announcement_that_was_theirs() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"p_a\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"p_a\",\"delta\":\"{\\\"path\\\":\\\"a.txt\\\",\\\"line_end\\\":2}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"p_a\"}\n\n",
        "data: {\"type\":\"tool-input-start\",\"id\":\"p_b\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"p_b\",\"delta\":\"{\\\"path\\\":\\\"b.txt\\\",\\\"line_end\\\":4}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"p_b\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"f_b\",\"toolName\":\"read_file\",\"input\":{\"line_end\":4,\"path\":\"b.txt\"}}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"f_a\",\"toolName\":\"read_file\",\"input\":{\"line_end\":2,\"path\":\"a.txt\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    let announced: Vec<_> = completion
        .tool_calls
        .iter()
        .map(|call| (call.id.as_str(), call.provisional_id.as_ref().map(ToolCallId::as_str)))
        .collect();
    assert_eq!(announced, vec![("f_b", Some("p_b")), ("f_a", Some("p_a"))]);
    assert_eq!(completion.provider_result_fault, None);
}

#[test]
fn the_same_arguments_written_differently_are_still_the_same_arguments() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"provisional\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"provisional\",\"delta\":\"{ \\\"path\\\" : \\\"a.txt\\\" }\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"provisional\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"final\",\"toolName\":\"read_file\",\"input\":{\"path\":\"a.txt\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(
        completion.tool_calls[0].provisional_id.as_ref().map(ToolCallId::as_str),
        Some("provisional"),
    );
}

#[test]
fn a_call_arguing_for_something_else_is_not_taken_for_one_that_was_announced() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"provisional\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"provisional\",\"delta\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"provisional\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"final\",\"toolName\":\"read_file\",\"input\":{\"path\":\"b.txt\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].provisional_id, None);
    assert_eq!(completion.tool_calls[0].arguments_json, r#"{"path":"b.txt"}"#);
    assert_eq!(completion.provider_result_fault, None);
}

#[test]
fn a_call_under_another_tools_name_is_not_taken_for_one_that_was_announced() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"provisional\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"provisional\",\"delta\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"provisional\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"final\",\"toolName\":\"write_file\",\"input\":{\"path\":\"a.txt\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls[0].provisional_id, None);
}

#[test]
fn a_call_with_no_arguments_and_nothing_announced_has_nothing_to_run() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(
        completion.provider_result_fault,
        Some(ProviderResultFault::InvalidToolInput)
    );
}

#[test]
fn a_repeated_id_may_not_reach_for_arguments_it_did_not_announce() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls.len(), 2);
    assert_eq!(completion.tool_calls[1].arguments_json, "");
    assert_eq!(completion.provider_result_fault, None);
}

#[test]
fn a_call_reaching_for_arguments_another_call_already_took_has_nothing_to_run() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"provisional\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"provisional\",\"delta\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"provisional\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"final\",\"toolName\":\"read_file\",\"input\":{\"path\":\"a.txt\"}}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"provisional\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls.len(), 2);
    assert_eq!(completion.tool_calls[1].arguments_json, "");
    assert_eq!(
        completion.provider_result_fault,
        Some(ProviderResultFault::InvalidToolInput)
    );
}

#[test]
fn arguments_that_are_not_one_document_are_kept_as_the_provider_sent_them() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"read_file\",\"input\":\"{\\\"path\\\":\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls[0].arguments_json, "{\"path\":");
    assert_eq!(
        completion.tool_calls[0].argument_integrity(),
        ArgumentIntegrity::MalformedJson
    );
}

#[test]
fn arguments_that_are_neither_text_nor_a_document_are_no_arguments_at_all() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"read_file\",\"input\":42}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls[0].arguments_json, "");
    assert_eq!(
        completion.tool_calls[0].argument_integrity(),
        ArgumentIntegrity::MalformedJson
    );
}

#[test]
fn arguments_that_arrived_as_a_document_are_serialized_rather_than_dropped() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"dynamic_tool\",\"input\":[1,{\"nested\":true}]}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    assert_eq!(completion.tool_calls[0].arguments_json, r#"[1,{"nested":true}]"#);
}

#[test]
fn two_documents_are_the_same_when_they_say_the_same_thing() {
    assert!(serialized_equal("{\"a\":1}", "{ \"a\" : 1 }"));
    assert!(serialized_equal("", ""));
    assert!(!serialized_equal("{\"a\":1}", "{\"a\":1.0}"));
    assert!(!serialized_equal("{\"a\":1}", "{\"a\":1,\"b\":2}"));
}

#[test]
fn text_that_is_not_a_document_matches_nothing_but_itself() {
    assert!(serialized_equal("{\"a\":", "{\"a\":"));
    assert!(!serialized_equal("{\"a\":", "{\"a\": "));
}

/// A stream driven by a decoder that was told what the request advertised.
fn settled_expecting(tool: &str, body: &str) -> ProviderCompletion {
    let mut decoder = StreamDecoder::new().expecting_provider_tool(ToolName::new(tool).unwrap());
    let mut events = decoder.push(body.as_bytes()).expect("a well-formed stream");
    events.extend(decoder.end().expect("a well-formed stream"));
    match events.pop() {
        Some(StreamEvent::Finished(completion)) => *completion,
        other => panic!("a stream must end with its completion, got {other:?}"),
    }
}

const PRICED_METADATA: &str = concat!(
    "data: {\"type\":\"response-metadata\",\"modelId\":\"provider/resolved\",",
    "\"timestamp\":\"2026-07-29T03:31:07.000Z\"}\n\n",
);

/// A `finish` event carrying a full priced record.
fn priced_finish(usage: &str, gateway: &str) -> String {
    format!(
        "data: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"stop\"}},\
             \"usage\":{usage},\"providerMetadata\":{{\"gateway\":{gateway}}}}}\n\n",
        usage = usage,
        gateway = gateway,
    )
}

const FULL_USAGE: &str = concat!(
    "{\"inputTokens\":{\"total\":130,\"cacheRead\":20,\"cacheWrite\":10},",
    "\"outputTokens\":{\"total\":25,\"reasoning\":5}}",
);
const FULL_GATEWAY: &str = concat!(
    "{\"generationId\":\"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV\",\"cost\":\"0.0123\",",
    "\"routing\":{\"canonicalSlug\":\"provider/canonical\"}}",
);

#[test]
fn a_turn_says_what_it_spent_and_what_it_cost() {
    let completion = settled(&format!(
        "{PRICED_METADATA}{finish}",
        finish = priced_finish(FULL_USAGE, FULL_GATEWAY),
    ));

    assert_eq!(completion.usage.input_tokens, Some(130));
    assert_eq!(completion.usage.output_tokens, Some(25));
    assert_eq!(completion.usage.reasoning_tokens, Some(5));
    let billing = completion.billing.expect("a fully priced record");
    assert_eq!(billing.model.as_str(), "provider/canonical");
    assert!((billing.total_cost - 0.0123).abs() < 1e-12);
    assert_eq!(billing.input_tokens, 130);
    assert_eq!(billing.output_tokens, 25);
    assert_eq!(billing.cache_read_tokens, 20);
    assert_eq!(billing.cache_write_tokens, 10);
    assert_eq!(billing.reasoning_tokens, Some(5));
    assert_eq!(
        billing.created_at,
        GatewayTimestamp::parse("2026-07-29T03:31:07.000Z").unwrap(),
    );
}

#[test]
fn only_the_searches_the_gateway_ran_itself_are_billed_as_searches() {
    let completion = settled(&format!(
        concat!(
            "{PRICED_METADATA}",
            "data: {{\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"web_search\",\"input\":{{}},\"providerExecuted\":true}}\n\n",
            "data: {{\"type\":\"tool-call\",\"toolCallId\":\"c2\",\"toolName\":\"image_search\",\"input\":{{}},\"providerExecuted\":true}}\n\n",
            "data: {{\"type\":\"tool-call\",\"toolCallId\":\"c3\",\"toolName\":\"read_file\",\"input\":{{}},\"providerExecuted\":true}}\n\n",
            "data: {{\"type\":\"tool-call\",\"toolCallId\":\"c4\",\"toolName\":\"web_search\",\"input\":{{}}}}\n\n",
            "{finish}",
        ),
        PRICED_METADATA = PRICED_METADATA,
        finish = priced_finish(FULL_USAGE, FULL_GATEWAY),
    ));

    assert_eq!(
        completion
            .billing
            .expect("a fully priced record")
            .billable_web_search_calls,
        2,
    );
}

#[test]
fn a_total_trogonai_cannot_read_is_a_total_nobody_counted() {
    let completion = settled(concat!(
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"},",
        "\"usage\":{\"inputTokens\":{\"total\":-1},\"outputTokens\":{\"total\":\"5\"}}}\n\n",
    ));

    assert_eq!(completion.finish_reason, Some(FinishReason::Stop));
    assert_eq!(completion.usage, ProviderUsage::default());
}

#[test]
fn a_turn_that_says_nothing_about_what_it_spent_is_not_a_free_turn() {
    let completion = settled("data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n");

    assert_eq!(completion.usage, ProviderUsage::default());
    assert_eq!(completion.billing, None);
}

#[test]
fn a_record_trogonai_cannot_price_in_full_is_no_record() {
    let cases = [
        (
            "no cost",
            FULL_USAGE,
            r#"{"routing":{"canonicalSlug":"provider/canonical"}}"#,
        ),
        (
            "a cost that is not a number",
            FULL_USAGE,
            r#"{"cost":"free","routing":{"canonicalSlug":"provider/canonical"}}"#,
        ),
        (
            "a cost below zero",
            FULL_USAGE,
            r#"{"cost":"-0.01","routing":{"canonicalSlug":"provider/canonical"}}"#,
        ),
        (
            "a cost that is not finite",
            FULL_USAGE,
            r#"{"cost":"inf","routing":{"canonicalSlug":"provider/canonical"}}"#,
        ),
        ("no routing", FULL_USAGE, r#"{"cost":"0.01"}"#),
        (
            "an empty slug",
            FULL_USAGE,
            r#"{"cost":"0.01","routing":{"canonicalSlug":""}}"#,
        ),
        (
            "a slug with a space in it",
            FULL_USAGE,
            r#"{"cost":"0.01","routing":{"canonicalSlug":"provider canonical"}}"#,
        ),
        (
            "no input total",
            r#"{"inputTokens":{},"outputTokens":{"total":25}}"#,
            FULL_GATEWAY,
        ),
        (
            "no output total",
            r#"{"inputTokens":{"total":130},"outputTokens":{}}"#,
            FULL_GATEWAY,
        ),
        (
            "more read from cache than went in",
            r#"{"inputTokens":{"total":10,"cacheRead":11},"outputTokens":{"total":25}}"#,
            FULL_GATEWAY,
        ),
        (
            "more written to cache than went in",
            r#"{"inputTokens":{"total":10,"cacheWrite":11},"outputTokens":{"total":25}}"#,
            FULL_GATEWAY,
        ),
        (
            "more reasoning than came out",
            r#"{"inputTokens":{"total":130},"outputTokens":{"total":5,"reasoning":6}}"#,
            FULL_GATEWAY,
        ),
    ];

    for (what, usage, gateway) in cases {
        let completion = settled(&format!(
            "{PRICED_METADATA}{finish}",
            finish = priced_finish(usage, gateway),
        ));
        assert_eq!(completion.billing, None, "{what}");
    }
}

#[test]
fn reasoning_counts_reach_the_turn_without_a_price_and_bad_ones_are_dropped() {
    let cases = [
        (r#"{"total":25,"reasoning":5}"#, Some(5)),
        (r#"{"total":25}"#, None),
        (r#"{"total":25,"reasoning":null}"#, None),
        (r#"{"total":25,"reasoning":"5"}"#, None),
        (r#"{"total":25,"reasoning":-1}"#, None),
        (r#"{"total":25,"reasoning":26}"#, None),
    ];
    for (output, reasoning) in cases {
        let completion = settled(&format!(
            "data: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"stop\"}},\
                 \"usage\":{{\"inputTokens\":{{\"total\":130}},\"outputTokens\":{output}}}}}\n\n"
        ));

        assert_eq!(completion.billing, None, "{output}");
        assert_eq!(completion.usage.reasoning_tokens, reasoning, "{output}");
        assert_eq!(completion.usage.input_tokens, Some(130), "{output}");
        assert_eq!(completion.usage.output_tokens, Some(25), "{output}");
    }
}

#[test]
fn a_record_with_no_reasoning_to_report_is_still_a_record() {
    for output in [r#"{"total":25}"#, r#"{"total":25,"reasoning":null}"#] {
        let completion = settled(&format!(
            "{PRICED_METADATA}{finish}",
            finish = priced_finish(
                &format!(r#"{{"inputTokens":{{"total":130}},"outputTokens":{output}}}"#),
                FULL_GATEWAY,
            ),
        ));

        let billing = completion.billing.expect("a fully priced record");
        assert_eq!(billing.reasoning_tokens, None);
        assert_eq!(billing.cache_read_tokens, 0);
        assert_eq!(billing.cache_write_tokens, 0);
    }
}

#[test]
fn a_turn_with_no_time_on_it_cannot_be_priced() {
    let completion = settled(&priced_finish(FULL_USAGE, FULL_GATEWAY));

    assert_eq!(completion.billing, None);
    assert_eq!(completion.usage.input_tokens, Some(130));
}

#[test]
fn a_response_that_gives_two_different_times_has_given_none() {
    let completion = settled(&format!(
        concat!(
            "{PRICED_METADATA}",
            "data: {{\"type\":\"response-metadata\",\"timestamp\":\"2026-07-29T03:31:08.000Z\"}}\n\n",
            "data: {{\"type\":\"response-metadata\",\"timestamp\":\"2026-07-29T03:31:07.000Z\"}}\n\n",
            "{finish}",
        ),
        PRICED_METADATA = PRICED_METADATA,
        finish = priced_finish(FULL_USAGE, FULL_GATEWAY),
    ));

    assert_eq!(completion.billing, None);
}

#[test]
fn a_response_that_says_the_same_time_twice_has_still_said_it() {
    let completion = settled(&format!(
        "{PRICED_METADATA}{PRICED_METADATA}{finish}",
        PRICED_METADATA = PRICED_METADATA,
        finish = priced_finish(FULL_USAGE, FULL_GATEWAY),
    ));

    assert!(completion.billing.is_some());
}

#[test]
fn a_time_trogonai_cannot_read_is_worse_than_no_time_at_all() {
    for metadata in [
        "data: {\"type\":\"response-metadata\",\"timestamp\":\"yesterday\"}\n\n",
        "data: {\"type\":\"response-metadata\",\"timestamp\":1753759867000}\n\n",
    ] {
        let completion = settled(&format!(
            "{metadata}{PRICED_METADATA}{finish}",
            metadata = metadata,
            PRICED_METADATA = PRICED_METADATA,
            finish = priced_finish(FULL_USAGE, FULL_GATEWAY),
        ));

        assert_eq!(completion.billing, None, "{metadata}");
    }
}

#[test]
fn a_response_that_names_two_different_models_is_not_to_be_trusted() {
    let completion = settled(concat!(
        "data: {\"type\":\"response-metadata\",\"modelId\":\"provider/one\"}\n\n",
        "data: {\"type\":\"response-metadata\",\"modelId\":\"provider/two\"}\n\n",
        "data: [DONE]\n\n",
    ));

    assert!(completion.generation_metadata_invalid);
}

#[test]
fn a_model_name_trogonai_cannot_read_is_not_to_be_trusted_either() {
    for model in ["\"\"", "42", &format!("\"{}\"", "m".repeat(129))] {
        let completion = settled(&format!(
            "data: {{\"type\":\"response-metadata\",\"modelId\":{model}}}\n\ndata: [DONE]\n\n",
            model = model,
        ));

        assert!(completion.generation_metadata_invalid, "{model}");
    }
}

/// The detail a stream carrying one `error` event settles with.
fn failure_detail_of(error_event: &str) -> Option<String> {
    settled(&format!(
        "data: {error_event}\n\ndata: [DONE]\n\n",
        error_event = error_event,
    ))
    .provider_failure_detail
}

#[test]
fn a_provider_that_says_too_much_is_quoted_only_as_far_as_a_diagnostic_reads() {
    let long = "e".repeat(MAX_PROVIDER_FAILURE_DETAIL_BYTES * 2);
    let detail = failure_detail_of(&format!(r#"{{"type":"error","message":"{long}"}}"#, long = long,))
        .expect("a message is a reason");

    assert_eq!(detail.len(), MAX_PROVIDER_FAILURE_DETAIL_BYTES);
    assert!(detail.starts_with("provider_error: e"));
}

#[test]
fn a_reason_is_never_cut_through_the_middle_of_a_character() {
    // The prefix puts the cut one byte inside the last character it could
    // otherwise have kept.
    let head = "e".repeat(MAX_PROVIDER_FAILURE_DETAIL_BYTES - "provider_error: ".len() - 1);
    let detail = failure_detail_of(&format!(r#"{{"type":"error","message":"{head}é!"}}"#, head = head,))
        .expect("a message is a reason");

    assert!(detail.len() < MAX_PROVIDER_FAILURE_DETAIL_BYTES);
    assert!(detail.ends_with('e'));
}

#[test]
fn a_reason_that_is_only_blank_space_is_no_reason_at_all() {
    assert_eq!(failure_detail_of(r#"{"type":"error","code":"  \t  "}"#), None);
}

#[test]
fn a_blank_reason_still_ends_the_search_that_found_it() {
    // `providerError` would have answered, but `code` already did.
    assert_eq!(
        failure_detail_of(r#"{"type":"error","code":"  ","providerError":"route gone"}"#),
        None,
    );
}

#[test]
fn a_reason_is_kept_without_the_blank_space_around_it() {
    assert_eq!(
        failure_detail_of(r#"{"type":"error","code":"  provider_down  "}"#).as_deref(),
        Some("provider_down"),
    );
}

#[test]
fn a_code_and_a_message_are_quoted_together() {
    assert_eq!(
        failure_detail_of(r#"{"type":"error","error":{"code":"provider_down","message":"wafer route unavailable"}}"#)
            .as_deref(),
        Some("provider_down: wafer route unavailable"),
    );
}

#[test]
fn a_nested_error_gives_up_its_type_where_the_event_itself_would_not() {
    assert_eq!(
        failure_detail_of(
            r#"{"type":"error","error":{"type":"no_available_providers","message":"No providers are currently available"}}"#
        )
        .as_deref(),
        Some("no_available_providers: No providers are currently available"),
    );
}

#[test]
fn an_error_trogonai_cannot_read_leaves_the_search_to_carry_on() {
    assert_eq!(
        failure_detail_of(r#"{"type":"error","error":404,"providerError":"route gone"}"#).as_deref(),
        Some("provider_error: route gone"),
    );
}

#[test]
fn the_last_place_trogonai_looks_is_quoted_whatever_it_holds() {
    assert_eq!(
        failure_detail_of(r#"{"type":"error","providerError":404}"#).as_deref(),
        Some("404"),
    );
    assert_eq!(
        failure_detail_of(r#"{"type":"error","providerError":{"unexpected":true}}"#).as_deref(),
        Some(r#"{"unexpected":true}"#),
    );
}

#[test]
fn the_first_reason_trogonai_hears_is_the_one_it_keeps() {
    let completion = settled(concat!(
        "data: {\"type\":\"error\",\"message\":\"the first thing that went wrong\"}\n\n",
        "data: {\"type\":\"error\",\"message\":\"everything after it\"}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(
        completion.provider_failure_detail.as_deref(),
        Some("provider_error: the first thing that went wrong"),
    );
}

#[test]
fn a_turn_that_ends_on_a_provider_error_says_so_even_with_no_error_event() {
    let completion = settled(concat!(
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\",\"raw\":\"provider_error\"},",
        "\"error\":{\"code\":\"provider_down\",\"message\":\"wafer route unavailable\"}}\n\n",
    ));

    assert_eq!(completion.finish_reason, Some(FinishReason::ProviderError));
    assert_eq!(
        completion.provider_failure_detail.as_deref(),
        Some("provider_down: wafer route unavailable"),
    );
}

#[test]
fn a_turn_that_ends_well_is_not_searched_for_a_reason_it_did_not_fail_for() {
    let completion = settled(concat!(
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"},",
        "\"error\":{\"message\":\"a field nobody asked about\"}}\n\n",
    ));

    assert_eq!(completion.provider_failure_detail, None);
}

#[test]
fn a_call_the_gateway_ran_carries_the_answer_it_came_back_with() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{},\"providerExecuted\":true}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"result\":{\"results\":[{\"title\":\"ok\"}]}}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(
        completion.tool_calls[0].provider_result(),
        Some(r#"{"results":[{"title":"ok"}]}"#)
    );
    assert_eq!(completion.provider_result_fault, None);
    assert_eq!(completion.tool_admission(), ToolAdmission::Admitted);
}

#[test]
fn a_gateway_tool_trogonai_asked_for_is_the_gateways_even_when_the_call_says_nothing() {
    let completion = settled_expecting(
        "parallel_search",
        concat!(
            "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{}}\n\n",
            "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"result\":{\"results\":[]}}\n\n",
            "data: [DONE]\n\n",
        ),
    );

    assert_eq!(completion.tool_calls[0].provider_result(), Some(r#"{"results":[]}"#));
}

#[test]
fn a_tool_the_gateway_never_published_is_not_one_it_ran() {
    let completion = settled_expecting(
        "parallel_search",
        concat!(
            "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"read_file\",\"input\":{}}\n\n",
            "data: [DONE]\n\n",
        ),
    );

    assert_eq!(completion.tool_calls[0].provider_result(), None);
    assert_eq!(completion.provider_result_fault, None);
}

#[test]
fn a_flag_trogonai_cannot_read_is_never_read_as_a_call_trogonai_should_run() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{},\"providerExecuted\":\"yes\"}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(
        completion.provider_result_fault,
        Some(ProviderResultFault::MalformedProviderExecuted)
    );
}

#[test]
fn an_answer_to_a_call_trogonai_was_going_to_run_itself_is_a_contradiction() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"read_file\",\"input\":{\"path\":\"README.md\"}}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"providerExecuted\":true,\"result\":{\"ignored\":true}}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(completion.tool_calls[0].provider_result(), None);
    assert_eq!(
        completion.provider_result_fault,
        Some(ProviderResultFault::ProvenanceContradiction)
    );
}

#[test]
fn an_answer_trogonai_cannot_attribute_is_refused_however_it_failed_to_match() {
    for (result_event, expected) in [
        (
            "data: {\"type\":\"tool-result\",\"result\":{}}\n\n",
            ProviderResultFault::Identity(ToolIdentityFault::Absent),
        ),
        (
            "data: {\"type\":\"tool-result\",\"toolCallId\":\"\",\"result\":{}}\n\n",
            ProviderResultFault::Identity(ToolIdentityFault::Empty),
        ),
        (
            "data: {\"type\":\"tool-result\",\"toolCallId\":7,\"result\":{}}\n\n",
            ProviderResultFault::Identity(ToolIdentityFault::WrongType),
        ),
        (
            "data: {\"type\":\"tool-result\",\"toolCallId\":\"other\",\"result\":{}}\n\n",
            ProviderResultFault::Unmatched,
        ),
    ] {
        let completion = settled(&format!(
            concat!(
                "data: {{\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{{}},\"providerExecuted\":true}}\n\n",
                "{result_event}",
                "data: [DONE]\n\n",
            ),
            result_event = result_event,
        ));

        assert_eq!(completion.provider_result_fault, Some(expected), "{result_event}",);
    }
}

#[test]
fn an_answer_two_calls_could_claim_belongs_to_neither() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{},\"providerExecuted\":true}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{},\"providerExecuted\":true}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"result\":{\"results\":[]}}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(completion.tool_calls.len(), 2);
    assert_eq!(completion.provider_result_fault, Some(ProviderResultFault::Ambiguous));
    assert_eq!(
        completion.tool_admission(),
        ToolAdmission::RejectedProviderResult(ProviderResultFault::Ambiguous)
    );
}

#[test]
fn a_draft_answer_is_not_an_answer() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{},\"providerExecuted\":true}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"preliminary\":true,\"result\":{\"partial\":true}}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(completion.tool_calls[0].provider_result(), None);
    assert_eq!(
        completion.tool_admission(),
        ToolAdmission::RejectedProviderResult(ProviderResultFault::MissingResult)
    );
}

#[test]
fn a_draft_gives_way_to_the_answer_that_follows_it() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{},\"providerExecuted\":true}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"preliminary\":true,\"result\":{\"draft\":1}}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"result\":{\"answer\":2}}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(completion.tool_calls[0].provider_result(), Some(r#"{"answer":2}"#));
    assert_eq!(completion.provider_result_fault, None);
}

#[test]
fn nothing_that_arrives_after_an_answer_replaces_it() {
    for late in [
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"preliminary\":true,\"result\":{\"late\":2}}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"result\":{\"late\":2}}\n\n",
    ] {
        let completion = settled(&format!(
            concat!(
                "data: {{\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{{}},\"providerExecuted\":true}}\n\n",
                "data: {{\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"result\":{{\"final\":1}}}}\n\n",
                "{late}",
                "data: [DONE]\n\n",
            ),
            late = late,
        ));

        assert_eq!(completion.tool_calls[0].provider_result(), Some(r#"{"final":1}"#),);
        assert_eq!(
            completion.provider_result_fault,
            Some(ProviderResultFault::DuplicateResult),
        );
    }
}

#[test]
fn an_answer_event_that_answers_nothing_is_a_missing_answer() {
    for body in [
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"result\":null}\n\n",
    ] {
        let completion = settled(&format!(
            concat!(
                "data: {{\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{{}},\"providerExecuted\":true}}\n\n",
                "{body}",
                "data: [DONE]\n\n",
            ),
            body = body,
        ));

        assert_eq!(
            completion.provider_result_fault,
            Some(ProviderResultFault::MissingResult),
            "{body}",
        );
    }
}

#[test]
fn a_draft_flag_trogonai_cannot_read_leaves_the_answer_unfiled() {
    let completion = settled(concat!(
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"parallel_search\",\"input\":{},\"providerExecuted\":true}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"c1\",\"preliminary\":\"yes\",\"result\":{\"bad\":true}}\n\n",
        "data: [DONE]\n\n",
    ));

    assert_eq!(
        completion.provider_result_fault,
        Some(ProviderResultFault::MalformedPreliminary)
    );
}

#[test]
fn only_a_tool_the_gateway_publishes_is_a_tool_the_gateway_runs() {
    assert_eq!(
        expected_provider_tool(
            r#"{"tools":[{"type":"provider","id":"gateway.perplexity_search","name":"perplexity_search"}]}"#
        ),
        Some(ToolName::new("perplexity_search").unwrap()),
    );
    assert_eq!(
        expected_provider_tool(
            r#"{"tools":[{"type":"function","id":"gateway.parallel_search","name":"parallel_search"}]}"#
        ),
        None,
    );
    assert_eq!(
        expected_provider_tool(r#"{"tools":[{"type":"provider","id":"mine","name":"parallel_search"}]}"#),
        None,
    );
    assert_eq!(
        expected_provider_tool(r#"{"prompt":"call gateway.parallel_search with name parallel_search","tools":[]}"#),
        None,
    );
    assert_eq!(expected_provider_tool("not json"), None);
}

#[test]
fn an_event_split_across_two_reads_is_still_one_event() {
    let body = "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"whole\"}\n\n";
    let (head, tail) = body.split_at(20);

    let mut decoder = StreamDecoder::new();
    assert!(decoder.push(head.as_bytes()).unwrap().is_empty());
    assert_eq!(
        decoder.push(tail.as_bytes()).unwrap(),
        vec![StreamEvent::Content("whole".to_owned())]
    );
}

#[test]
fn carriage_returns_and_comments_are_framing_and_not_content() {
    let completion = settled(concat!(
        ": keep-alive\r\n",
        "event: message\r\n",
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"answer\"}\r\n\r\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\r\n\r\n",
        "data: [DONE]\r\n\r\n",
    ));

    assert_eq!(completion.content.as_deref(), Some("answer"));
}

#[test]
fn the_provider_that_served_the_turn_is_read_off_the_finish_routing() {
    let routed = settled(concat!(
        "data: {\"type\":\"text-start\",\"id\":\"t1\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"},\"providerMetadata\":{\"gateway\":{\"routing\":{\"originalModelId\":\"anthropic/claude-sonnet-5\",\"resolvedProvider\":\"anthropic\",\"finalProvider\":\"bedrock\"}}}}\n\n",
    ));
    assert_eq!(
        routed.served_provider.as_ref().map(ServedProvider::as_str),
        Some("bedrock")
    );

    let resolved_only = settled(
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"},\"providerMetadata\":{\"gateway\":{\"routing\":{\"resolvedProvider\":\"vertex\"}}}}\n\n",
    );
    assert_eq!(
        resolved_only.served_provider.as_ref().map(ServedProvider::as_str),
        Some("vertex")
    );

    let malformed = settled(
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"},\"providerMetadata\":{\"gateway\":{\"routing\":{\"finalProvider\":\"has space\"}}}}\n\n",
    );
    assert_eq!(malformed.served_provider, None);
    assert_eq!(malformed.finish_reason, Some(FinishReason::Stop));

    let unrouted = settled("data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n");
    assert_eq!(unrouted.served_provider, None);
}

#[test]
fn the_gateway_generation_identity_is_read_off_whichever_event_carries_it() {
    let completion = settled(&format!(
        concat!(
            "data: {{\"type\":\"text-start\",\"id\":\"t1\",\"providerMetadata\":{{\"gateway\":{{\"generationId\":\"{generation}\"}}}}}}\n\n",
            "data: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"stop\"}}}}\n\n",
        ),
        generation = GENERATION,
    ));

    assert_eq!(
        completion.generation_id.as_ref().map(GenerationId::as_str),
        Some(GENERATION)
    );
    assert!(!completion.generation_metadata_invalid);
}

#[test]
fn two_generation_identities_in_one_turn_is_metadata_trogonai_cannot_trust() {
    let completion = settled(concat!(
        "data: {\"type\":\"text-start\",\"id\":\"t1\",\"providerMetadata\":{\"gateway\":{\"generationId\":\"gen_01ARZ3NDEKTSV4RRFFQ69G5FAV\"}}}\n\n",
        "data: {\"type\":\"text-end\",\"id\":\"t1\",\"providerMetadata\":{\"gateway\":{\"generationId\":\"gen_01BRZ3NDEKTSV4RRFFQ69G5FAV\"}}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    ));

    assert!(completion.generation_metadata_invalid);
}

#[test]
fn a_provider_failure_names_both_the_code_and_what_it_meant() {
    let completion = settled(concat!(
        "data: {\"type\":\"error\",\"error\":{\"code\":\"no_available_providers\",\"message\":\"No providers are currently available\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\"}}\n\n",
    ));

    assert_eq!(
        completion.provider_failure_detail.as_deref(),
        Some("no_available_providers: No providers are currently available")
    );
    assert_eq!(completion.finish_reason, Some(FinishReason::ProviderError));
}

#[test]
fn a_provider_failure_with_only_a_message_still_says_something() {
    let completion = settled(concat!(
        "data: {\"type\":\"error\",\"message\":\"wafer route unavailable\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\"}}\n\n",
    ));

    assert_eq!(
        completion.provider_failure_detail.as_deref(),
        Some("provider_error: wafer route unavailable")
    );
}

#[test]
fn a_gateway_stream_timeout_is_named_by_its_structured_code() {
    let completion = settled(concat!(
        "data: {\"type\":\"error\",\"error\":{\"code\":\"gateway_stream_timeout\",\"message\":\"stream exceeded maximum duration\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\"}}\n\n",
    ));

    assert_eq!(
        completion.provider_failure_cause,
        Some(ProviderFailureCause::GatewayStreamTimeout)
    );
    assert_eq!(
        completion.provider_failure_detail.as_deref(),
        Some("gateway_stream_timeout: stream exceeded maximum duration")
    );
}

#[test]
fn a_finish_only_gateway_stream_timeout_is_still_named() {
    let completion = settled(
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\",\"raw\":\"gateway_stream_timeout\"}}\n\n",
    );

    assert_eq!(completion.finish_reason, Some(FinishReason::ProviderError));
    assert_eq!(
        completion.provider_failure_cause,
        Some(ProviderFailureCause::GatewayStreamTimeout)
    );
}

#[test]
fn matching_prose_without_the_structured_code_is_not_a_timeout() {
    let root: Value = serde_json::from_str(
        r#"{"type":"error","error":{"code":"provider_error","message":"gateway_stream_timeout"}}"#,
    )
    .expect("json");
    assert_eq!(super::provider_failure_cause(root.as_object().expect("object")), None);
}

#[test]
fn replay_is_carried_on_a_successful_turn() {
    let completion = settled(concat!(
        "data: {\"type\":\"reasoning-start\",\"id\":\"r1\",\"providerMetadata\":{\"openai\":{\"itemId\":\"r-reason\"}}}\n\n",
        "data: {\"type\":\"reasoning-end\",\"id\":\"r1\"}\n\n",
        "data: {\"type\":\"text-start\",\"id\":\"t1\"}\n\n",
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"visible\"}\n\n",
        "data: {\"type\":\"text-end\",\"id\":\"t1\"}\n\n",
        "data: {\"type\":\"tool-input-start\",\"id\":\"q-call\",\"toolName\":\"read_file\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"q-call\",\"toolName\":\"read_file\",\"input\":{\"path\":\"file\"},\"providerMetadata\":{\"vertex\":{\"thoughtSignature\":\"signature\"}}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    ));

    let replay = completion.provider_state_json.as_deref().expect("provider replay");
    assert!(replay.contains("r-reason"));
    assert!(replay.contains("signature"));
}

#[test]
fn an_event_that_is_not_json_is_skipped_rather_than_fatal() {
    let completion = settled(concat!(
        "data: {\"type\":\"text-delta\",\n\n",
        "data: [1,2,3]\n\n",
        "data: {\"delta\":\"typeless\"}\n\n",
        "data: {\"type\":\"text-delta\",\"delta\":\"kept\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    ));

    assert_eq!(completion.content.as_deref(), Some("kept"));
}

#[test]
fn an_event_longer_than_the_cap_is_refused_rather_than_buffered() {
    let mut decoder = StreamDecoder::with_max_event_line_bytes(64);
    let oversized = format!("data: {{\"type\":\"text-delta\",\"delta\":\"{}\"}}\n", "x".repeat(256));

    assert!(matches!(
        decoder.push(oversized.as_bytes()),
        Err(ProviderError::Malformed(_))
    ));
}

#[test]
fn every_member_of_the_reasoning_family_is_reasoning() {
    for event_type in ["reasoning-delta", "reasoning-start", "reasoning-part"] {
        let mut decoder = StreamDecoder::new();
        let events = decoder
            .push(format!("data: {{\"type\":\"{event_type}\",\"delta\":\"why\"}}\n").as_bytes())
            .expect("a decoded event");
        assert_eq!(events, vec![StreamEvent::Reasoning("why".to_owned())]);
    }
}
#[test]
fn ultrafast_serving_requires_terminal_gateway_confirmation() {
    for metadata_key in ["providerMetadata", "provider_metadata"] {
        for (wire, expected) in [
            ("ultrafast", Some(ServedServiceTier::Ultrafast)),
            ("default", Some(ServedServiceTier::Standard)),
            ("priority", Some(ServedServiceTier::Priority)),
            ("unknown", None),
        ] {
            let event = serde_json::json!({"type":"finish", "finishReason":{"unified":"stop"}, metadata_key:{"gateway":{"serviceTier":wire}}});
            assert_eq!(settled(&format!("data: {event}\n\n")).served_service_tier, expected);
        }
    }
    for event in [
        serde_json::json!({"type":"finish", "finishReason":{"unified":"stop"}}),
        serde_json::json!({"type":"finish", "finishReason":{"unified":"stop"}, "providerMetadata":{"openai":{"serviceTier":"ultrafast"}}}),
        serde_json::json!({"type":"finish", "finishReason":{"unified":"stop"}, "providerOptions":{"openai":{"serviceTier":"ultrafast"}}}),
    ] {
        assert_eq!(settled(&format!("data: {event}\n\n")).served_service_tier, None);
    }
}

#[derive(Clone, Copy)]
enum Item<'a> {
    Unmarked,
    Unphased,
    Phased(&'a str),
}

struct Said<'a> {
    id: &'a str,
    item: Item<'a>,
    fragments: &'a [&'a str],
}

impl Said<'_> {
    fn text(&self) -> String {
        self.fragments.concat()
    }

    fn events(&self) -> String {
        let mut start = serde_json::json!({"type": "text-start", "id": self.id});
        match self.item {
            Item::Unmarked => {}
            Item::Unphased => {
                start["providerMetadata"] = serde_json::json!({"openai": {"itemId": self.id}});
            }
            Item::Phased(phase) => {
                start["providerMetadata"] = serde_json::json!({"openai": {"itemId": self.id, "phase": phase}});
            }
        }
        let mut body = sse(&start);
        for fragment in self.fragments {
            body.push_str(&sse(
                &serde_json::json!({"type": "text-delta", "id": self.id, "delta": fragment}),
            ));
        }
        body.push_str(&sse(&serde_json::json!({"type": "text-end", "id": self.id})));
        body
    }
}

fn sse(event: &Value) -> String {
    format!("data: {event}\n\n")
}

const STOPPED: &str = "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n";

const COMMENTARY_THEN_ANSWER: [Said<'static>; 2] = [
    Said {
        id: "A",
        item: Item::Phased("commentary"),
        fragments: &["Hi! What would ", "you like help with?"],
    },
    Said {
        id: "B",
        item: Item::Phased("final_answer"),
        fragments: &["Hi! What can ", "I help you with?"],
    },
];

fn turn(messages: &[Said<'_>]) -> String {
    let mut body: String = messages.iter().map(Said::events).collect();
    body.push_str(STOPPED);
    body
}

fn content_chunks(events: &[StreamEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Content(chunk) => Some(chunk.as_str()),
            _ => None,
        })
        .collect()
}

fn finished(events: &[StreamEvent]) -> &ProviderCompletion {
    match events.last() {
        Some(StreamEvent::Finished(completion)) => completion,
        other => panic!("a stream must end with its completion, got {other:?}"),
    }
}

fn replay_parts(completion: &ProviderCompletion) -> Vec<Value> {
    let replay = completion.provider_state_json.as_deref().expect("a replay");
    match serde_json::from_str(replay).expect("json") {
        Value::Array(parts) => parts,
        other => panic!("a replay is a list of parts, got {other}"),
    }
}

fn span<'c>(content: &'c str, part: &Value) -> &'c str {
    let offset = usize::try_from(part["offset"].as_u64().expect("an offset")).expect("fits");
    let length = usize::try_from(part["length"].as_u64().expect("a length")).expect("fits");
    &content[offset..offset + length]
}

#[test]
fn provider_messages_in_one_turn_are_set_apart_by_a_blank_line() {
    let cases: [(&[Said<'_>], &str, usize); 7] = [
        (
            &COMMENTARY_THEN_ANSWER,
            "Hi! What would you like help with?\n\nHi! What can I help you with?",
            1,
        ),
        (
            &[
                Said {
                    id: "A",
                    item: Item::Unphased,
                    fragments: &["First."],
                },
                Said {
                    id: "B",
                    item: Item::Unphased,
                    fragments: &["Second."],
                },
            ],
            "First.\n\nSecond.",
            1,
        ),
        (
            &[
                Said {
                    id: "A",
                    item: Item::Phased("final_answer"),
                    fragments: &["One."],
                },
                Said {
                    id: "B",
                    item: Item::Phased("final_answer"),
                    fragments: &["Two."],
                },
                Said {
                    id: "C",
                    item: Item::Phased("final_answer"),
                    fragments: &["Three."],
                },
            ],
            "One.\n\nTwo.\n\nThree.",
            2,
        ),
        (
            &[
                Said {
                    id: "A",
                    item: Item::Phased("commentary"),
                    fragments: &["Checking."],
                },
                Said {
                    id: "E",
                    item: Item::Phased("commentary"),
                    fragments: &[],
                },
                Said {
                    id: "B",
                    item: Item::Phased("final_answer"),
                    fragments: &["Done."],
                },
            ],
            "Checking.\n\nDone.",
            1,
        ),
        (
            &[
                Said {
                    id: "0",
                    item: Item::Unmarked,
                    fragments: &["Paris is "],
                },
                Said {
                    id: "1",
                    item: Item::Unmarked,
                    fragments: &["the capital."],
                },
            ],
            "Paris is the capital.",
            0,
        ),
        (
            &[
                Said {
                    id: "A",
                    item: Item::Phased("final_answer"),
                    fragments: &["Paris is "],
                },
                Said {
                    id: "1",
                    item: Item::Unmarked,
                    fragments: &["the capital."],
                },
            ],
            "Paris is the capital.",
            0,
        ),
        (
            &[
                Said {
                    id: "0",
                    item: Item::Unmarked,
                    fragments: &["Paris is "],
                },
                Said {
                    id: "B",
                    item: Item::Phased("final_answer"),
                    fragments: &["the capital."],
                },
            ],
            "Paris is the capital.",
            0,
        ),
    ];
    for (messages, expected, separators) in cases {
        let events = decode(&turn(messages)).expect("a well-formed stream");
        let chunks = content_chunks(&events);
        let completion = finished(&events);
        let content = completion.content.as_deref().expect("content");

        assert_eq!(content, expected);
        assert_eq!(chunks.concat(), content);
        assert_eq!(
            chunks
                .iter()
                .filter(|chunk| **chunk == ProviderReplay::MESSAGE_SEPARATOR)
                .count(),
            separators
        );

        if completion.provider_state_json.is_none() {
            assert!(messages.iter().all(|message| matches!(message.item, Item::Unmarked)));
            continue;
        }
        let parts = replay_parts(completion);
        assert_eq!(parts.len(), messages.len());
        for (message, part) in messages.iter().zip(&parts) {
            assert_eq!(span(content, part), message.text());
            let openai = &part["providerOptions"]["openai"];
            match message.item {
                Item::Unmarked => assert!(part.get("providerOptions").is_none()),
                Item::Unphased => {
                    assert_eq!(openai["itemId"], message.id);
                    assert!(openai.get("phase").is_none());
                }
                Item::Phased(phase) => {
                    assert_eq!(openai["itemId"], message.id);
                    assert_eq!(openai["phase"], phase);
                }
            }
        }
    }
}

#[test]
fn a_tool_the_gateway_ran_between_two_messages_keeps_both_messages_and_the_call() {
    let mut body = Said {
        id: "A",
        item: Item::Phased("commentary"),
        fragments: &["Searching."],
    }
    .events();
    body.push_str(concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"call\",\"toolName\":\"exa_search\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"call\",\"delta\":\"{\\\"query\\\":\\\"trogonai\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"call\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"call\",\"toolName\":\"exa_search\",\"input\":{\"query\":\"trogonai\"},\"providerExecuted\":true}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"call\",\"result\":{\"results\":{}}}\n\n",
    ));
    body.push_str(&turn(&[Said {
        id: "B",
        item: Item::Phased("final_answer"),
        fragments: &["Found ", "it."],
    }]));

    let events = decode(&body).expect("a well-formed stream");
    let completion = finished(&events);

    assert_eq!(completion.content.as_deref(), Some("Searching.\n\nFound it."));
    assert_eq!(content_chunks(&events).concat(), "Searching.\n\nFound it.");
    assert_eq!(completion.tool_calls.len(), 1);
    let parts = replay_parts(completion);
    assert_eq!(parts.len(), 3);
    assert_eq!(
        (&parts[0]["offset"], &parts[0]["length"]),
        (&serde_json::json!(0), &serde_json::json!(10))
    );
    assert_eq!(parts[1]["toolCallId"], "call");
    assert_eq!(
        (&parts[2]["offset"], &parts[2]["length"]),
        (&serde_json::json!(12), &serde_json::json!(9))
    );
}

#[test]
fn text_from_a_part_that_never_started_still_follows_the_separator() {
    let mut body = Said {
        id: "A",
        item: Item::Phased("commentary"),
        fragments: &["One."],
    }
    .events();
    body.push_str(concat!(
        "data: {\"type\":\"text-start\",\"id\":\"E\",\"providerMetadata\":{\"openai\":{\"itemId\":\"E\",\"phase\":\"final_answer\"}}}\n\n",
        "data: {\"type\":\"text-delta\",\"id\":\"Z\",\"delta\":\"Two.\"}\n\n",
    ));
    body.push_str(STOPPED);

    let events = decode(&body).expect("a well-formed stream");
    let completion = finished(&events);

    assert_eq!(completion.content.as_deref(), Some("One.\n\nTwo."));
    let parts = replay_parts(completion);
    assert_eq!(parts.len(), 3);
    assert_eq!(
        (&parts[2]["offset"], &parts[2]["length"]),
        (&serde_json::json!(6), &serde_json::json!(4))
    );
}

#[test]
fn a_ceiling_may_fall_inside_the_separator_while_every_word_is_still_handed_on() {
    let first = "Hi! What would you like help with?";
    let mut decoder = StreamDecoder::new().capturing_at_most(first.len() + 1);
    let mut events = decoder
        .push(turn(&COMMENTARY_THEN_ANSWER).as_bytes())
        .expect("a well-formed stream");
    events.extend(decoder.end().expect("a well-formed stream"));
    let completion = finished(&events);

    assert_eq!(
        completion.content.as_deref(),
        Some("Hi! What would you like help with?\n")
    );
    assert_eq!(
        content_chunks(&events).concat(),
        "Hi! What would you like help with?\n\nHi! What can I help you with?"
    );
    assert_eq!(completion.provider_state_json, None);
}
