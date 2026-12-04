use std::time::{Duration, SystemTime};

use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::tokens::ToolUsage;

use super::*;
use crate::compaction_trace::SessionTraceJournal;
use crate::diagnostics::SessionDiagnostics;

fn written_down(sent: Vec<ToolNetworkCall>) -> Vec<TracedNetworkCall> {
    let journal = SessionTraceJournal::new(SessionDiagnostics::new());
    let clock = FixedClock::new();
    let mut execution = ToolExecutionResult::success(String::new());
    execution.network_calls = sent;
    StepJournal::new(
        &*journal,
        &clock,
        CallOrigin {
            turn: std::num::NonZeroU64::new(2),
            step: std::num::NonZeroU64::new(1),
            subagent: None,
        },
    )
    .record_tool_calls(&ToolCallId::new("call-1").unwrap(), &execution);
    journal.lock().network_calls().to_vec()
}

fn request(kind: ToolNetworkCallKind) -> ToolNetworkCall {
    ToolNetworkCall::new(
        kind,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        Duration::from_millis(40),
    )
}

#[test]
fn a_search_a_model_answered_is_a_model_call_made_for_the_search() {
    let calls = written_down(vec![ToolNetworkCall {
        status: Some(200),
        model: Some("search-worker".to_owned()),
        usage: Some(ToolUsage {
            input_tokens: 10,
            output_tokens: 5,
            web_search_requests: 2,
        }),
        ..request(ToolNetworkCallKind::WebSearch)
    }]);

    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].kind(), NetworkCallKind::WebSearch);
    assert_eq!(calls[0].purpose(), Some(ModelPurpose::WebSearch));
    assert_eq!(calls[0].model().text(), "search-worker");
    assert_eq!(calls[0].origin().turn.map(std::num::NonZeroU64::get), Some(2));
}

#[test]
fn a_search_no_model_answered_is_a_network_call_and_not_a_model_call() {
    let calls = written_down(vec![ToolNetworkCall {
        status: Some(200),
        ..request(ToolNetworkCallKind::WebSearch)
    }]);

    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].purpose(), None);
}

#[test]
fn a_request_that_failed_is_written_down_as_failed() {
    let calls = written_down(vec![ToolNetworkCall {
        failure: Some("timeout".to_owned()),
        ..request(ToolNetworkCallKind::WebFetch)
    }]);

    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].kind(), NetworkCallKind::WebFetchTarget);
    assert!(calls[0].is_error(), "{calls:?}");
    assert_eq!(
        calls[0].started_at(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        "the time the tool saw it go out, not when the step heard about it"
    );
}

#[test]
fn a_call_that_sent_nothing_writes_nothing() {
    assert!(written_down(Vec::new()).is_empty());
}
