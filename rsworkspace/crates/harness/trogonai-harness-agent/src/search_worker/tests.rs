use std::sync::Mutex;

use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_contracts::{Delivery, NetworkFailure, NetworkFailureCause, ProviderError};
use trogonai_harness_tooling::web_search_backends::{parallel_search, perplexity_search};
use trogonai_harness_tooling::web_search_contract::{ResultItem, SearchBudget, Source};
use trogonai_harness_types::{FinishReason, Provenance, ToolCall, ToolCallId, ToolName};

use super::*;

/// A transport that answers once and remembers what it was handed.
struct Answering {
    answer: Mutex<Option<Result<WorkerAnswer, ProviderError>>>,
    seen: Mutex<Option<Sent>>,
}

/// What one turn looked like on its way out.
#[derive(Debug, Clone)]
struct Sent {
    payload: String,
    expected_tool: String,
    deadline: Duration,
    attempts: usize,
    model: String,
    chat_url: String,
}

impl Answering {
    fn with(answer: Result<WorkerAnswer, ProviderError>) -> Self {
        Self {
            answer: Mutex::new(Some(answer)),
            seen: Mutex::new(None),
        }
    }

    fn sent(&self) -> Sent {
        self.seen
            .lock()
            .expect("the turn is recorded once")
            .clone()
            .expect("the transport was asked")
    }

    fn body(&self) -> Value {
        serde_json::from_str(&self.sent().payload).expect("a body that is JSON")
    }
}

#[async_trait]
impl WorkerStream for Answering {
    async fn stream(&self, turn: WorkerTurn<'_>) -> Result<WorkerAnswer, ProviderError> {
        *self.seen.lock().expect("the turn is recorded once") = Some(Sent {
            payload: turn.payload.to_owned(),
            expected_tool: turn.expected_tool.to_owned(),
            deadline: turn.deadline,
            attempts: turn.config.attempts.get(),
            model: turn.config.model.as_str().to_owned(),
            chat_url: turn.config.chat_url.as_str().to_owned(),
        });
        self.answer
            .lock()
            .expect("the answer is only taken once")
            .take()
            .unwrap_or_else(|| Err(ProviderError::Malformed("asked twice".into())))
    }
}

/// A transport nobody is allowed to reach.
struct Unreachable;

#[async_trait]
impl WorkerStream for Unreachable {
    async fn stream(&self, _turn: WorkerTurn<'_>) -> Result<WorkerAnswer, ProviderError> {
        panic!("a search that cannot go out must not be sent");
    }
}

fn config() -> WorkerConfig {
    WorkerConfig::new(
        Credential::new("sk-test").expect("a non-empty credential"),
        ModelId::new("anthropic/claude-haiku-4-5").expect("a well-formed model id"),
        ChatUrl::from_override("http://127.0.0.1:8080/v1/chat").expect("a loopback override the gateway accepts"),
        0,
    )
}

fn search() -> SearchRequest {
    SearchRequest {
        backend: perplexity_search(),
        query: "what changed in the spec".to_owned(),
        allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
        budget: SearchBudget::default(),
        cancel: CancelToken::new(),
    }
}

fn searched(body: &str) -> WorkerAnswer {
    WorkerAnswer {
        status: HttpStatus::new(200),
        completion: ProviderCompletion {
            tool_calls: vec![ToolCall {
                id: ToolCallId::new("r-call").expect("a call id"),
                name: ToolName::new("perplexity_search").expect("a tool name"),
                arguments_json: "{}".to_owned(),
                provenance: Provenance::ProviderExecuted {
                    result: body.to_owned(),
                },
                provisional_id: None,
                issued_as: None,
                resolved_display_target: None,
            }],
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        },
    }
}

#[test]
fn the_pages_the_provider_found_are_the_answer_the_search_gives_back() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Ok(searched(
        &json!({ "results": [{ "url": "https://example.com/a", "title": "A" }] }).to_string(),
    )));

    let response =
        block_on(execute_search_worker(&worker, &config(), &search(), &cancel)).expect("a worker that searched");

    assert_eq!(
        response.content,
        vec![ResultItem::Search(trogonai_harness_tooling::SearchBlock {
            tool_use_id: "r-call".to_owned(),
            content: vec![Source {
                title: "A".to_owned(),
                url: "https://example.com/a".to_owned(),
            }],
        })]
    );
}

#[test]
fn the_worker_is_told_to_use_the_tool_the_provider_runs_itself() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Ok(searched("[]")));

    block_on(execute_search_worker(&worker, &config(), &search(), &cancel)).expect("a worker that searched");

    let body = worker.body();
    assert_eq!(body["toolChoice"], json!({ "type": "required" }));
    assert_eq!(body["tools"][0]["type"], json!("provider"));
    assert_eq!(body["tools"][0]["id"], json!("gateway.perplexity_search"));
    assert_eq!(worker.sent().expected_tool, "perplexity_search");
}

#[test]
fn the_worker_is_shown_the_question_and_told_what_it_is_for() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Ok(searched("[]")));

    block_on(execute_search_worker(&worker, &config(), &search(), &cancel)).expect("a worker that searched");

    let body = worker.body();
    assert_eq!(body["prompt"][0]["role"], json!("system"));
    assert_eq!(body["prompt"][1]["role"], json!("user"));
    assert_eq!(
        body["prompt"][1]["content"][0]["text"],
        json!("what changed in the spec")
    );
    assert_eq!(body["maxOutputTokens"], json!(4096));
}

#[test]
fn a_backend_that_runs_a_different_tool_is_asked_for_that_one() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Ok(WorkerAnswer {
        status: HttpStatus::new(200),
        completion: ProviderCompletion {
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        },
    }));
    let request = SearchRequest {
        backend: parallel_search(),
        ..search()
    };

    block_on(execute_search_worker(&worker, &config(), &request, &cancel)).expect("a worker that answered");

    assert_eq!(worker.body()["tools"][0]["id"], json!("gateway.parallel_search"));
    assert_eq!(worker.sent().expected_tool, "parallel_search");
}

#[test]
fn a_search_that_names_both_domain_filters_never_reaches_the_gateway() {
    let cancel = CancelToken::new();
    let request = SearchRequest {
        allowed_domains: vec!["example.com".to_owned()],
        blocked_domains: vec!["spam.example".to_owned()],
        ..search()
    };

    let failure = block_on(execute_search_worker(&Unreachable, &config(), &request, &cancel))
        .expect_err("a search that contradicts itself");

    assert!(matches!(failure, WorkerFailureError::Undescribable(_)));
}

#[test]
fn a_caller_who_already_stopped_sends_nothing() {
    let cancel = CancelToken::new();
    cancel.cancel();

    let failure = block_on(execute_search_worker(&Unreachable, &config(), &search(), &cancel))
        .expect_err("a caller that had already stopped");

    assert!(matches!(failure, WorkerFailureError::Cancelled));
}

#[test]
fn stopping_the_search_itself_stops_the_search() {
    let cancel = CancelToken::new();
    let request = search();
    request.cancel.cancel();

    let failure = block_on(execute_search_worker(&Unreachable, &config(), &request, &cancel))
        .expect_err("a search somebody stopped");

    assert!(matches!(failure, WorkerFailureError::Cancelled));
}

#[test]
fn a_turn_that_never_left_is_a_stream_failure() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Err(ProviderError::Transport {
        message: "no route to host".into(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::TransportInterrupted,
            delivery: Delivery::DefinitelyUnsent,
        },
    }));

    let failure =
        block_on(execute_search_worker(&worker, &config(), &search(), &cancel)).expect_err("a turn that never left");

    assert!(matches!(failure, WorkerFailureError::Stream(_)));
}

#[test]
fn a_turn_that_may_have_been_served_is_a_stream_failure() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Err(ProviderError::Transport {
        message: "connection reset by peer".into(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::TransportInterrupted,
            delivery: Delivery::PossiblySent,
        },
    }));

    let failure = block_on(execute_search_worker(&worker, &config(), &search(), &cancel))
        .expect_err("a turn that may have been served");

    assert!(matches!(failure, WorkerFailureError::Stream(_)));
}

#[test]
fn a_gateway_that_answered_no_is_not_read_as_a_search() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Ok(WorkerAnswer {
        status: HttpStatus::new(503),
        completion: ProviderCompletion::default(),
    }));

    let failure =
        block_on(execute_search_worker(&worker, &config(), &search(), &cancel)).expect_err("a gateway that said no");

    assert!(matches!(failure, WorkerFailureError::Refused(status) if status == HttpStatus::new(503)));
}

#[test]
fn a_search_that_asked_for_no_retries_is_still_asked_once() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Ok(searched("[]")));

    block_on(execute_search_worker(&worker, &config(), &search(), &cancel)).expect("a worker that searched");

    assert_eq!(worker.sent().attempts, 1);
}

#[test]
fn the_transport_is_told_where_to_send_the_turn_and_how_long_it_has() {
    let cancel = CancelToken::new();
    let worker = Answering::with(Ok(searched("[]")));

    block_on(execute_search_worker(&worker, &config(), &search(), &cancel)).expect("a worker that searched");

    let sent = worker.sent();
    assert_eq!(sent.chat_url, "http://127.0.0.1:8080/v1/chat");
    assert_eq!(sent.model, "anthropic/claude-haiku-4-5");
    assert_eq!(sent.deadline, SearchBudget::default().timeout);
}
