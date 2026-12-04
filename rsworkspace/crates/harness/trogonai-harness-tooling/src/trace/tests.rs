use super::*;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

fn call_id() -> ToolCallId {
    ToolCallId::new("q-call").expect("a call id")
}

fn call(name: &str, millis: u64) -> TracedToolCall {
    TracedToolCall::finished(
        call_id(),
        &tool(name),
        SystemTime::UNIX_EPOCH,
        Duration::from_millis(millis),
        ToolCallOutcome::Succeeded,
        "{}",
        "ok",
    )
}

#[test]
fn the_ring_keeps_the_most_recent_calls_in_the_order_they_happened() {
    let mut trace = ToolCallTrace::new();
    for index in 0..TRACE_CAPACITY as u64 + 3 {
        trace.record(call("read_file", index));
    }

    assert_eq!(trace.len(), TRACE_CAPACITY);
    assert_eq!(trace.calls()[0].duration(), Duration::from_millis(3));
    assert_eq!(
        trace.calls()[TRACE_CAPACITY - 1].duration(),
        Duration::from_millis(TRACE_CAPACITY as u64 + 2)
    );
}

#[test]
fn lifetime_totals_cover_every_outcome_after_window_eviction() {
    let mut trace = ToolCallTrace::new();
    for index in 0..TRACE_CAPACITY as u64 + 3 {
        let outcome = if index % 4 == 0 {
            ToolCallOutcome::Rejected
        } else {
            ToolCallOutcome::Succeeded
        };
        trace.record(TracedToolCall::finished(
            call_id(),
            &tool("shell"),
            SystemTime::UNIX_EPOCH,
            Duration::from_millis(5),
            outcome,
            "{}",
            "ok",
        ));
    }

    let stats = trace.lifetime_stats();
    assert_eq!(stats.total_calls, TRACE_CAPACITY as u64 + 3);
    assert_eq!(
        stats.count_for(ToolCallOutcome::Succeeded) + stats.count_for(ToolCallOutcome::Rejected),
        stats.total_calls
    );
    assert!(stats.count_for(ToolCallOutcome::Rejected) > 0);
    assert_eq!(
        stats.total_duration,
        Duration::from_millis((TRACE_CAPACITY as u64 + 3) * 5)
    );
    assert_eq!(trace.calls().len(), TRACE_CAPACITY);

    trace.clear();
    assert_eq!(trace.lifetime_stats(), ToolCallLifetimeStats::default());
}

#[test]
fn asking_for_fewer_calls_than_were_made_answers_with_the_recent_ones() {
    let mut trace = ToolCallTrace::new();
    for index in 0..10 {
        trace.record(call("read_file", index));
    }

    let latest = trace.latest(4);
    assert_eq!(latest.len(), 4);
    assert_eq!(latest[0].duration(), Duration::from_millis(6));
    assert_eq!(latest[3].duration(), Duration::from_millis(9));
    assert_eq!(trace.latest(100).len(), 10, "asking for more is not an error");
}

#[test]
fn a_long_argument_is_clipped_and_its_real_size_kept() {
    let huge = "a".repeat(MAX_ARGUMENTS_BYTES.max(MAX_RESULT_BYTES) + 200);
    let recorded = TracedToolCall::finished(
        call_id(),
        &tool("read_file"),
        SystemTime::UNIX_EPOCH,
        Duration::ZERO,
        ToolCallOutcome::Succeeded,
        &huge,
        &huge,
    );

    let arguments = recorded.payloads().arguments().expect("recorded");
    assert_eq!(arguments.text().len(), MAX_ARGUMENTS_BYTES);
    assert_eq!(arguments.total_bytes(), huge.len());

    let result = recorded.payloads().result().expect("recorded");
    assert_eq!(result.text().len(), MAX_RESULT_BYTES);
    assert_eq!(result.total_bytes(), huge.len());
}

#[test]
fn a_fetched_page_never_reaches_the_trace() {
    let recorded = TracedToolCall::finished(
        call_id(),
        &tool("web_fetch"),
        SystemTime::UNIX_EPOCH,
        Duration::ZERO,
        ToolCallOutcome::Succeeded,
        r#"{"url":"https://rust-fixture.invalid/private"}"#,
        "the whole page",
    );

    assert_eq!(recorded.payloads(), &TracedPayloads::Withheld);
    assert!(recorded.payloads().arguments().is_none());
    assert!(recorded.payloads().result().is_none());
    assert_eq!(
        recorded.name().text(),
        "web_fetch",
        "the call itself is still on the record"
    );
}

#[test]
fn a_withheld_payload_is_not_an_empty_one() {
    let empty = TracedToolCall::finished(
        call_id(),
        &tool("read_file"),
        SystemTime::UNIX_EPOCH,
        Duration::ZERO,
        ToolCallOutcome::Succeeded,
        "",
        "",
    );
    assert!(
        matches!(empty.payloads(), TracedPayloads::Recorded { .. }),
        "both empty trace cases retain zeroed buffers"
    );
}

#[test]
fn a_result_is_recorded_without_the_envelope_the_model_was_shown() {
    let recorded = TracedToolCall::finished(
        call_id(),
        &tool("read_file"),
        SystemTime::UNIX_EPOCH,
        Duration::ZERO,
        ToolCallOutcome::Succeeded,
        "{}",
        "<path>README.md</path>\n<content>\nbody\n</content>",
    );
    assert_eq!(recorded.payloads().result().expect("recorded").text(), "body");
}

#[test]
fn a_name_past_the_ceiling_is_clipped_rather_than_refused() {
    let long = "t".repeat(MAX_NAME_BYTES + 10);
    let recorded = call(&long, 0);
    assert_eq!(recorded.name().text().len(), MAX_NAME_BYTES);
    assert_eq!(recorded.name().total_bytes(), long.len());
}

#[test]
fn tool_call_outcome_labels_remain_exact() {
    let cases = [
        (ToolCallOutcome::Succeeded, "succeeded", true),
        (ToolCallOutcome::Rejected, "rejected", false),
        (ToolCallOutcome::CommandFailed, "command_failed", false),
        (ToolCallOutcome::ToolFailed, "tool_failed", false),
        (ToolCallOutcome::RuntimeFailed, "runtime_failed", false),
    ];
    for (outcome, label, success) in cases {
        assert_eq!(outcome.label(), label);
        assert_eq!(outcome.succeeded(), success);
    }
    assert_eq!(ToolCallOutcome::Succeeded as u8, 0);
}
