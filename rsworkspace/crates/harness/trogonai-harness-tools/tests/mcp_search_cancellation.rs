//! Cancellation and result contracts through the registered MCP search tool.

#[path = "support/mcp_catalogue_cancellation.rs"]
mod support;

use support::Operation::Search;

#[test]
fn cancelling_started_search_drops_the_read_before_the_tool_future_is_dropped() {
    support::started_tool_cancellation(Search);
}

#[test]
fn cancelling_started_search_settles_dispatch_and_allows_a_same_session_retry() {
    support::started_dispatch_cancellation(Search);
}

#[test]
fn precancelled_search_never_enters_the_catalogue() {
    support::precancelled_tool(Search);
}

#[test]
fn precancelled_search_dispatch_never_enters_the_catalogue() {
    support::precancelled_dispatch(Search);
}

#[test]
fn an_ordinary_search_response_preserves_its_content_and_observations() {
    support::ordinary_tool_response(Search);
}

#[test]
fn an_ordinary_search_dispatch_preserves_its_content_and_observations() {
    support::ordinary_dispatch_response(Search);
}

#[test]
fn simultaneous_ready_search_prefers_cancellation_before_the_next_tool_poll() {
    support::simultaneous_ready_tool_cancellation(Search);
}

#[test]
fn simultaneous_ready_search_dispatch_publishes_no_observations() {
    support::simultaneous_ready_dispatch_cancellation(Search);
}

#[test]
fn default_search_success_preserves_the_tool_response_without_cancellation() {
    support::default_tool_response(Search, support::DefaultReply::Success);
}

#[test]
fn default_search_success_cancel_while_pending_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Search,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_search_success_reply_then_cancel_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Search,
        support::DefaultReply::Success,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_search_success_cancel_then_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Search,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_search_success_cancel_during_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Search,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelDuringReply,
    );
}

#[test]
fn default_search_success_preserves_the_dispatch_response_without_cancellation() {
    support::default_dispatch_response(Search, support::DefaultReply::Success);
}

#[test]
fn default_search_success_cancel_while_pending_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Search,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_search_success_reply_then_cancel_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Search,
        support::DefaultReply::Success,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_search_success_cancel_then_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Search,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_search_success_cancel_during_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Search,
        support::DefaultReply::Success,
        support::DefaultOrdering::CancelDuringReply,
    );
}

#[test]
fn default_search_runtime_error_preserves_the_tool_response_without_cancellation() {
    support::default_tool_response(Search, support::DefaultReply::Error);
}

#[test]
fn default_search_runtime_error_cancel_while_pending_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Search,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_search_runtime_error_reply_then_cancel_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Search,
        support::DefaultReply::Error,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_search_runtime_error_cancel_then_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Search,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_search_runtime_error_cancel_during_reply_settles_before_tool_returns_cancelled() {
    support::default_tool_cancellation(
        Search,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelDuringReply,
    );
}

#[test]
fn default_search_runtime_error_preserves_the_dispatch_response_without_cancellation() {
    support::default_dispatch_response(Search, support::DefaultReply::Error);
}

#[test]
fn default_search_runtime_error_cancel_while_pending_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Search,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelWhilePending,
    );
}

#[test]
fn default_search_runtime_error_reply_then_cancel_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Search,
        support::DefaultReply::Error,
        support::DefaultOrdering::ReplyThenCancel,
    );
}

#[test]
fn default_search_runtime_error_cancel_then_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Search,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelThenReply,
    );
}

#[test]
fn default_search_runtime_error_cancel_during_reply_settles_before_dispatch_returns_cancelled() {
    support::default_dispatch_cancellation(
        Search,
        support::DefaultReply::Error,
        support::DefaultOrdering::CancelDuringReply,
    );
}
