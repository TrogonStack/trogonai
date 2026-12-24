use super::*;

fn result(status: PersistedToolStatus, output: &str) -> PersistedToolResult {
    PersistedToolResult::new(
        ToolCallId::new("call_deferred").expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        status,
        output,
    )
}

#[test]
fn a_status_a_person_reads_is_the_same_word_a_reader_parses() {
    for status in [PersistedToolStatus::Success, PersistedToolStatus::Failure] {
        assert_eq!(
            serde_json::to_value(status).expect("a status is a name"),
            serde_json::Value::from(status.label())
        );
    }
}

#[test]
fn a_deferred_result_is_recognised_only_by_the_exact_sentence_trogonai_wrote() {
    let deferred = result(PersistedToolStatus::Failure, ToolDeferral::NotExecuted.output());
    assert!(deferred.is_deferred());
    assert!(!deferred.is_context_deferred());

    for near_miss in ["Not executed\n", "not executed", "tool failed"] {
        let other = result(PersistedToolStatus::Failure, near_miss);
        assert!(!other.is_deferred(), "{near_miss:?} is a tool's own failure");
    }
}

#[test]
fn a_succeeding_call_is_never_a_deferral_whatever_it_printed() {
    let succeeded = result(PersistedToolStatus::Success, ToolDeferral::NotExecuted.output());
    assert!(!succeeded.is_deferred());
    assert!(!succeeded.is_context_deferred());
}

#[test]
fn a_context_deferral_is_both_a_deferral_and_the_context_one() {
    let deferred = result(PersistedToolStatus::Failure, ToolDeferral::ContextChanged.output());
    assert!(deferred.is_deferred());
    assert!(deferred.is_context_deferred());
    assert_eq!(
        deferred.deferral().and_then(ToolDeferral::status_label),
        Some("Reading project instructions before continuing:")
    );
}

#[test]
fn deferring_a_call_writes_the_output_that_classifies_it() {
    let deferred = PersistedToolResult::deferred(
        ToolCallId::new("r-call").expect("a call id"),
        ToolName::new("write_file").expect("a tool name"),
        ToolDeferral::ContextChanged,
    );
    assert_eq!(deferred.deferral(), Some(ToolDeferral::ContextChanged));
    assert_eq!(deferred.memory.output_bytes(), deferred.output.len());
}

#[test]
fn a_cancelled_call_is_recorded_as_a_failure_the_file_can_hold() {
    assert_eq!(
        PersistedToolStatus::from(ToolStatus::Cancelled),
        PersistedToolStatus::Failure
    );
    assert!(PersistedToolStatus::from(ToolStatus::Success).succeeded());
}
