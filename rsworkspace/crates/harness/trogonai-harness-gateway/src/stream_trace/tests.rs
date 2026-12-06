use std::num::NonZeroU64;
use std::sync::Arc;

use serde_json::json;
use trogonai_harness_host::trace::CapturingTraceSink;

use super::*;

fn recording() -> (StreamDiagnostics, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled().with_sink(sink.clone());
    (StreamDiagnostics::new().with_tracer(tracer), sink)
}

#[test]
fn every_event_the_gateway_documents_is_named_back_the_way_it_arrived() {
    for name in [
        "response-metadata",
        "text-start",
        "text-delta",
        "text-end",
        "reasoning-start",
        "reasoning-delta",
        "reasoning-end",
        "tool-input-start",
        "tool-input-delta",
        "tool-input-end",
        "tool-call",
        "tool-result",
        "source",
        "file",
        "raw",
        "error",
        "start",
        "start-step",
        "finish-step",
        "finish",
    ] {
        assert_eq!(SseEventType::named(name).label(), name);
    }
}

#[test]
fn an_event_trogonai_has_no_name_for_is_not_given_the_providers_name_for_it() {
    assert_eq!(SseEventType::named("text-middle"), SseEventType::Unknown);
    assert_eq!(SseEventType::named("").label(), "unknown");
    assert_eq!(
        SseEventType::named("finish\nevent type=start").label(),
        "unknown",
        "a provider must not be able to write a second trace line by naming an event after it"
    );
}

#[test]
fn a_payload_with_nothing_to_classify_is_invalid_however_it_got_that_way() {
    assert_eq!(SseEventType::of(&json!({"delta": "hi"})), SseEventType::Invalid);
    assert_eq!(
        SseEventType::of(&json!({"type": 7})),
        SseEventType::Invalid,
        "a type that is not a string names nothing"
    );
    assert_eq!(SseEventType::of(&json!(["finish"])), SseEventType::Invalid);
    assert_eq!(SseEventType::of(&json!(null)), SseEventType::Invalid);
}

#[test]
fn a_provider_whose_events_did_not_nest_is_written_down_by_reason() {
    let (diagnostics, sink) = recording();

    diagnostics.stream_state_anomaly(StreamStateAnomaly::ConflictingStart);
    diagnostics.stream_state_anomaly(StreamStateAnomaly::UnmatchedOrLateDelta);

    let lines = sink.lines();
    assert!(lines[0].contains("[sse] event=stream_state_anomaly reason=conflicting_start"));
    assert!(lines[1].contains("[sse] event=stream_state_anomaly reason=unmatched_or_late_delta"));
}

#[test]
fn every_anomaly_is_named_the_way_the_gateway_names_it() {
    assert_eq!(StreamStateAnomaly::InvalidStart.label(), "invalid_start");
    assert_eq!(StreamStateAnomaly::ConflictingStart.label(), "conflicting_start");
    assert_eq!(StreamStateAnomaly::LateStart.label(), "late_start");
    assert_eq!(
        StreamStateAnomaly::UnmatchedOrLateDelta.label(),
        "unmatched_or_late_delta"
    );
    assert_eq!(
        StreamStateAnomaly::UnmatchedOrDuplicateEnd.label(),
        "unmatched_or_duplicate_end"
    );
}

#[test]
fn an_events_preview_says_the_shape_without_saying_what_was_in_it() {
    let (diagnostics, sink) = recording();

    diagnostics.parsed_event(
        &json!({"type": "text-delta", "id": "t1", "delta": "the user's home address"}),
        64,
    );

    let written = sink.written();
    assert!(written.contains("[sse] event type=text-delta bytes=64 preview="));
    assert!(
        !written.contains("home address"),
        "a preview is dropped keys and elided values, not the payload"
    );
    assert!(
        !written.contains("\"id\""),
        "the keys are as revealing as the values here"
    );
}

#[test]
fn an_event_that_was_not_json_at_all_is_recorded_by_the_size_of_what_failed() {
    let (diagnostics, sink) = recording();

    diagnostics.malformed_event(19);

    assert!(
        sink.written()
            .contains("[sse] event type=invalid bytes=19 preview=<invalid-json>")
    );
}

#[test]
fn a_stream_that_ended_says_how_and_what_it_ended_as() {
    let (diagnostics, sink) = recording();

    diagnostics.sse_termination("valid_finish", Some(FinishReason::ToolCalls));

    assert!(
        sink.written()
            .contains("[stream] termination cause=valid_finish finish_reason=tool-calls")
    );
}

#[test]
fn a_stream_that_stopped_before_saying_why_says_that_too() {
    let (diagnostics, sink) = recording();

    diagnostics.sse_termination("eof_without_finish", None);

    assert!(
        sink.written()
            .contains("[stream] termination cause=eof_without_finish finish_reason=(none)")
    );
    assert_eq!(finish_reason_label(None), "(none)");
}

#[test]
fn a_termination_is_filed_against_the_request_only_when_the_request_was_named() {
    let (diagnostics, sink) = recording();

    diagnostics.sse_termination("read_failure", None);
    assert!(
        !sink.written().contains("event=sse_termination"),
        "with no model there is nothing tying the ending to a request"
    );

    let (diagnostics, sink) = recording();
    let diagnostics = diagnostics.for_model("anthropic/claude-opus-4");

    diagnostics.sse_termination("read_failure", Some(FinishReason::ProviderError));

    assert!(
        sink.written()
            .contains("[gateway] event=sse_termination cause=read_failure finish_reason=error")
    );
}

#[test]
fn the_model_that_answered_is_reported_against_the_one_that_was_asked_for() {
    let (diagnostics, sink) = recording();
    let mut diagnostics = diagnostics.for_model("anthropic/claude-opus-4");

    diagnostics.resolved_model("x-trogonai-resolved-model", "anthropic/claude-opus-4-20250101");

    assert!(sink.written().contains(
        "[gateway] event=resolved_model requested_model=anthropic/claude-opus-4 \
             source=x-trogonai-resolved-model resolved_model=anthropic/claude-opus-4-20250101"
    ));
}

#[test]
fn a_request_nothing_answered_for_is_reported_as_that() {
    let (diagnostics, sink) = recording();
    let mut diagnostics = diagnostics.for_model("openai/gpt-5");

    diagnostics.resolved_model_missing();

    assert!(
        sink.written()
            .contains("[gateway] event=resolved_model_missing requested_model=openai/gpt-5")
    );
}

#[test]
fn the_model_is_reported_once_however_many_places_it_turns_up() {
    let (diagnostics, sink) = recording();
    let mut diagnostics = diagnostics.for_model("openai/gpt-5");

    diagnostics.resolved_model("header", "openai/gpt-5-2025");
    diagnostics.resolved_model("sse.response-metadata.modelId", "openai/gpt-5-2025");
    diagnostics.resolved_model_missing();

    assert_eq!(sink.lines().len(), 1);
    assert!(sink.lines()[0].contains("source=header"));
}

#[test]
fn a_second_stream_reports_its_own_model_rather_than_inheriting_the_first_ones_silence() {
    let sink = Arc::new(CapturingTraceSink::new());

    let mut first = StreamDiagnostics::new()
        .with_tracer(Tracer::disabled().with_sink(sink.clone()))
        .for_model("openai/gpt-5");
    first.resolved_model("header", "openai/gpt-5-2025");

    let mut second = StreamDiagnostics::new()
        .with_tracer(Tracer::disabled().with_sink(sink.clone()))
        .for_model("anthropic/claude-opus-4");
    second.resolved_model("header", "anthropic/claude-opus-4-20250101");

    let lines = sink.lines();
    assert_eq!(lines.len(), 2);
    assert!(lines[1].contains("requested_model=anthropic/claude-opus-4"));
}

#[test]
fn a_stream_nobody_asked_a_question_about_says_nothing_about_a_model() {
    let (diagnostics, sink) = recording();
    let mut diagnostics = diagnostics;

    diagnostics.resolved_model("header", "openai/gpt-5-2025");
    diagnostics.resolved_model_missing();

    assert!(sink.written().is_empty());
}

#[test]
fn the_turn_a_line_belongs_to_is_carried_onto_it() {
    let (diagnostics, sink) = recording();
    let mut diagnostics = diagnostics
        .with_context(TraceContext::new().with_turn(NonZeroU64::new(4).expect("nonzero")))
        .for_model("openai/gpt-5");

    diagnostics.resolved_model_missing();

    assert!(sink.written().contains("event=resolved_model_missing turn_id=4"));
}
