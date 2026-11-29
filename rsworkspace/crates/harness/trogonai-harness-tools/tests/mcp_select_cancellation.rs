//! Cancellation and result contracts through the registered MCP select tool.

#[path = "support/mcp_catalogue_cancellation.rs"]
mod support;

use support::Operation::Select;

#[test]
fn cancelling_started_select_drops_the_read_before_the_tool_future_is_dropped() {
    support::started_tool_cancellation(Select);
}

#[test]
fn cancelling_started_select_settles_dispatch_and_allows_a_same_session_retry() {
    support::started_dispatch_cancellation(Select);
}

#[test]
fn precancelled_select_never_enters_the_catalogue() {
    support::precancelled_tool(Select);
}

#[test]
fn precancelled_select_dispatch_never_enters_the_catalogue() {
    support::precancelled_dispatch(Select);
}

#[test]
fn an_ordinary_select_response_preserves_its_content_and_observations() {
    support::ordinary_tool_response(Select);
}

#[test]
fn an_ordinary_select_dispatch_preserves_its_content_and_observations() {
    support::ordinary_dispatch_response(Select);
}

#[test]
fn simultaneous_ready_select_prefers_cancellation_before_the_next_tool_poll() {
    support::simultaneous_ready_tool_cancellation(Select);
}

#[test]
fn simultaneous_ready_select_dispatch_publishes_no_observations() {
    support::simultaneous_ready_dispatch_cancellation(Select);
}

#[test]
fn default_select_success_preserves_the_tool_response_without_cancellation() {
    support::default_tool_response(Select, support::DefaultReply::Success);
}

#[test]
fn default_select_success_cancel_while_pending_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_select_success_reply_then_cancel_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::Success,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_select_success_cancel_then_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_select_success_cancel_during_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelDuringReply,
    );
}

#[test]
fn default_select_success_preserves_the_dispatch_response_without_cancellation() {
    support::default_dispatch_response(Select, support::DefaultReply::Success);
}

#[test]
fn default_select_success_cancel_while_pending_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_select_success_reply_then_cancel_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::Success,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_select_success_cancel_then_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_select_success_cancel_during_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelDuringReply,
    );
}

#[test]
fn default_select_runtime_error_preserves_the_tool_response_without_cancellation() {
    support::default_tool_response(Select, support::DefaultReply::Error);
}

#[test]
fn default_select_runtime_error_cancel_while_pending_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_select_runtime_error_reply_then_cancel_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::Error,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_select_runtime_error_cancel_then_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_select_runtime_error_cancel_during_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelDuringReply,
    );
}

#[test]
fn default_select_runtime_error_preserves_the_dispatch_response_without_cancellation() {
    support::default_dispatch_response(Select, support::DefaultReply::Error);
}

#[test]
fn default_select_runtime_error_cancel_while_pending_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_select_runtime_error_reply_then_cancel_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::Error,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_select_runtime_error_cancel_then_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_select_runtime_error_cancel_during_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelDuringReply,
    );
}

#[test]
fn default_select_reported_refusal_preserves_the_tool_response_without_cancellation() {
    support::default_tool_response(Select, support::DefaultReply::ReportedRefusal);
}

#[test]
fn default_select_reported_refusal_cancel_while_pending_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::ReportedRefusal,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_select_reported_refusal_reply_then_cancel_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::ReportedRefusal,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_select_reported_refusal_cancel_then_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::ReportedRefusal,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_select_reported_refusal_cancel_during_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Select,
        support::DefaultReply::ReportedRefusal,
        support::DefaultOrdering::CancelDuringReply,
    );
}

#[test]
fn default_select_reported_refusal_preserves_the_dispatch_response_without_cancellation() {
    support::default_dispatch_response(Select, support::DefaultReply::ReportedRefusal);
}

#[test]
fn default_select_reported_refusal_cancel_while_pending_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::ReportedRefusal,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_select_reported_refusal_reply_then_cancel_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::ReportedRefusal,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_select_reported_refusal_cancel_then_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::ReportedRefusal,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_select_reported_refusal_cancel_during_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Select,
        support::DefaultReply::ReportedRefusal,
        support::DefaultOrdering::CancelDuringReply,
    );
}
