use serde_json::json;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::{
    IdentityField, MAX_CONVERSATION_IDENTITY_BYTES, ProviderUsage, ToolCall, ToolCallId, ToolIdentityFault, ToolName,
};

use super::*;
use crate::web_search_backends::{PERPLEXITY_SEARCH, perplexity_search};
use crate::web_search_contract::{SearchBackendId, SearchBudget, Source};

fn request() -> ProviderRequest {
    ProviderRequest {
        backend: perplexity_search(),
        query: "what changed in the spec".to_owned(),
        allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
        budget: SearchBudget::default(),
        cancel: CancelToken::new(),
    }
}

fn call(name: &str, result: &str) -> ToolCall {
    ToolCall {
        id: ToolCallId::new("r-call").expect("a call id"),
        name: ToolName::new(name).expect("a tool name"),
        arguments_json: "{}".to_owned(),
        provenance: Provenance::ProviderExecuted {
            result: result.to_owned(),
        },
        provisional_id: None,
        issued_as: None,
        resolved_display_target: None,
    }
}

fn searched(result: &str) -> ProviderCompletion {
    ProviderCompletion {
        tool_calls: vec![call("perplexity_search", result)],
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    }
}

fn only_error(completion: &ProviderCompletion) -> String {
    let response = normalize_completion(&request(), completion).expect("a backend trogonai has a name for");
    match response.content.as_slice() {
        [ResultItem::ErrorText(text)] => text.clone(),
        other => panic!("expected one error, got {other:?}"),
    }
}

#[test]
fn a_worker_that_searched_once_answers_with_the_pages_it_found() {
    let body = json!({ "results": [{ "url": "https://example.com/a", "title": "A" }] });
    let response =
        normalize_completion(&request(), &searched(&body.to_string())).expect("a backend trogonai has a name for");

    assert_eq!(
        response.content,
        vec![ResultItem::Search(SearchBlock {
            tool_use_id: "r-call".to_owned(),
            content: vec![Source {
                title: "A".to_owned(),
                url: "https://example.com/a".to_owned(),
            }],
        })]
    );
    assert_eq!(response.stop_reason.as_deref(), Some("stop"));
}

#[test]
fn the_search_that_actually_ran_is_the_one_that_is_billed() {
    let response = normalize_completion(&request(), &searched("[]")).expect("a backend trogonai has a name for");

    assert_eq!(
        response.usage,
        Some(ToolUsage {
            input_tokens: 0,
            output_tokens: 0,
            web_search_requests: 1,
        })
    );
}

#[test]
fn a_worker_that_did_not_search_is_billed_for_no_search() {
    let completion = ProviderCompletion {
        finish_reason: Some(FinishReason::Stop),
        usage: ProviderUsage {
            input_tokens: Some(11),
            output_tokens: Some(3),
            ..ProviderUsage::default()
        },
        ..ProviderCompletion::default()
    };
    let response = normalize_completion(&request(), &completion).expect("a backend trogonai has a name for");

    assert_eq!(
        response.usage,
        Some(ToolUsage {
            input_tokens: 11,
            output_tokens: 3,
            web_search_requests: 0,
        })
    );
    assert_eq!(only_error(&completion), NO_CALL);
}

#[test]
fn two_calls_that_cannot_be_told_apart_are_not_acted_on() {
    let completion = ProviderCompletion {
        tool_calls: vec![call("perplexity_search", "[]"), call("perplexity_search", "[]")],
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    };

    assert_eq!(only_error(&completion), DUPLICATE_IDENTITY);
}

#[test]
fn a_provider_executed_call_whose_arguments_are_not_json_is_not_acted_on() {
    let mut completion = searched("[]");
    completion.tool_calls[0].arguments_json = "{oops".to_owned();

    assert_eq!(only_error(&completion), MALFORMED_ARGUMENTS);
}

#[test]
fn the_decoders_own_finding_is_named_in_the_sentence_the_model_reads() {
    let mut completion = searched("[]");
    completion.provider_result_fault = Some(ProviderResultFault::Unmatched);

    assert_eq!(
        only_error(&completion),
        "provider search result identity is malformed (unmatched)"
    );

    completion.provider_result_fault = Some(ProviderResultFault::Identity(ToolIdentityFault::WrongType));

    assert_eq!(
        only_error(&completion),
        "provider search result identity is malformed (wrong_type)"
    );
}

#[test]
fn a_worker_that_called_something_other_than_the_search_is_not_believed() {
    let completion = ProviderCompletion {
        tool_calls: vec![call("parallel_search", "[]")],
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    };

    assert_eq!(only_error(&completion), UNEXPECTED_CALL);
}

#[test]
fn a_call_trogonai_would_have_had_to_run_itself_is_not_believed_either() {
    let mut completion = searched("[]");
    completion.tool_calls[0].provenance = Provenance::Local;

    assert_eq!(only_error(&completion), UNEXPECTED_CALL);
}

#[test]
fn a_worker_that_searched_twice_is_not_believed() {
    let mut second = call("perplexity_search", "[]");
    second.id = ToolCallId::new("t-call").expect("a call id");
    let completion = ProviderCompletion {
        tool_calls: vec![call("perplexity_search", "[]"), second],
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    };

    assert_eq!(only_error(&completion), MULTIPLE_CALLS);
}

#[test]
fn a_result_that_is_not_json_is_told_apart_from_a_search_that_found_nothing() {
    assert_eq!(
        only_error(&searched("not json at all")),
        "provider search result decode failed: the result was not JSON"
    );

    let found_nothing = normalize_completion(&request(), &searched("[]")).expect("a backend trogonai has a name for");

    assert_eq!(
        found_nothing.content,
        vec![ResultItem::Search(SearchBlock {
            tool_use_id: "r-call".to_owned(),
            content: Vec::new(),
        })]
    );
}

#[test]
fn a_worker_that_stopped_without_saying_why_is_given_the_reason_nobody_sent() {
    let mut completion = searched("[]");
    completion.finish_reason = None;
    let response = normalize_completion(&request(), &completion).expect("a backend trogonai has a name for");

    assert_eq!(
        response.content.last(),
        Some(&ResultItem::TerminalIncomplete(TerminalIncomplete {
            stop_reason: MISSING_FINISH.to_owned(),
            message: STOPPED_EARLY.to_owned(),
        }))
    );
    assert_eq!(response.stop_reason, None);
}

#[test]
fn a_worker_that_reported_a_failure_says_which_one() {
    for reason in [FinishReason::ProviderError, FinishReason::ContentFilter] {
        let mut completion = searched("[]");
        completion.finish_reason = Some(reason);
        let response = normalize_completion(&request(), &completion).expect("a backend trogonai has a name for");

        assert_eq!(
            response.content.last(),
            Some(&ResultItem::TerminalIncomplete(TerminalIncomplete {
                stop_reason: reason.label().to_owned(),
                message: REPORTED_FAILURE.to_owned(),
            }))
        );
        assert_eq!(response.stop_reason.as_deref(), Some(reason.label()));
    }
}

#[test]
fn a_pages_ceiling_is_the_requests_own_and_not_the_backends() {
    let body = json!([
        { "url": "https://example.com/a" },
        { "url": "https://example.com/b" },
    ]);
    let mut asking = request();
    asking.budget.max_results = 1;
    let response =
        normalize_completion(&asking, &searched(&body.to_string())).expect("a backend trogonai has a name for");

    match response.content.as_slice() {
        [ResultItem::Search(block)] => assert_eq!(block.content.len(), 1),
        other => panic!("expected one search, got {other:?}"),
    }
}

#[test]
fn an_identity_no_conversation_record_could_hold_is_refused_without_search_results() {
    let oversized = "i".repeat(MAX_CONVERSATION_IDENTITY_BYTES + 1);
    let completion = ProviderCompletion {
        tool_calls: vec![ToolCall {
            id: ToolCallId::new(&oversized).expect("a non-empty id"),
            name: ToolName::new("perplexity_search").expect("a tool name"),
            arguments_json: "{}".to_owned(),
            provenance: Provenance::ProviderExecuted {
                result: "{\"results\":[]}".to_owned(),
            },
            provisional_id: None,
            issued_as: None,
            resolved_display_target: None,
        }],
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    };
    let response = normalize_completion(&request(), &completion).expect("a backend trogonai has a name for");

    assert_eq!(response.content.len(), 1);
    assert_eq!(
        only_error(&completion),
        format!(
            "provider search tool identity cannot be stored ({}: too_long)",
            IdentityField::Id.label()
        )
    );
    assert_eq!(
        response.usage,
        Some(ToolUsage {
            input_tokens: 0,
            output_tokens: 0,
            web_search_requests: 0,
        })
    );
}

#[test]
fn a_backend_trogonai_has_no_tool_name_for_leaves_the_completion_unread() {
    let mut asking = request();
    asking.backend = SearchBackendId::new("something_else");

    assert_eq!(
        normalize_completion(&asking, &searched("[]")),
        Err(UnknownSearchBackendError("something_else".to_owned()))
    );
    assert_eq!(perplexity_search().as_str(), PERPLEXITY_SEARCH);
}
