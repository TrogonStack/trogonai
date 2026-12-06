use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::session::usage::TeamName;
use bytes::Bytes;
use futures_executor::block_on;
use trogonai_harness_host::http::HttpResponse;
use trogonai_harness_types::Credential;

use super::*;

const ASKED: &str = "gen_01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn asked() -> GenerationId {
    GenerationId::parse(ASKED).expect("a valid generation id")
}

fn authoritative_body() -> String {
    format!(
        r#"{{"data":{{"id":"{ASKED}","total_cost":0.00123,
            "upstream_inference_cost":0,"usage":0.00123,
            "created_at":"2026-05-22T00:00:00.000Z","model":"rust/provider-model",
            "is_byok":false,"provider_name":"provider","streamed":true,
            "finish_reason":"stop","latency":200,"generation_time":1500,
            "tokens_prompt":100,"tokens_completion":50,
            "native_tokens_prompt":100,"native_tokens_completion":50,
            "native_tokens_reasoning":0,"native_tokens_cached":20,
            "native_tokens_cache_creation":10,"billable_web_search_calls":2}}}}"#
    )
}

/// A transport that answers with a canned response and keeps what it was asked.
#[derive(Clone)]
struct Scripted {
    status: u16,
    body: String,
    failure: Option<fn() -> HttpError>,
    seen: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Scripted {
    fn answering(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            failure: None,
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn failing(failure: fn() -> HttpError) -> Self {
        Self {
            status: 0,
            body: String::new(),
            failure: Some(failure),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn only_request(&self) -> HttpRequest {
        let seen = self.seen.lock().expect("no panicking test");
        assert_eq!(seen.len(), 1, "expected exactly one request");
        seen[0].clone()
    }

    fn asked_nothing(&self) {
        assert!(self.seen.lock().expect("no panicking test").is_empty());
    }
}

#[async_trait]
impl HttpTransport for Scripted {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.seen.lock().expect("no panicking test").push(request);
        if let Some(failure) = self.failure {
            return Err(failure());
        }
        let chunks = self
            .body
            .clone()
            .into_bytes()
            .chunks(7)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect::<Vec<_>>();
        Ok(HttpResponse {
            status: self.status,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

fn credential() -> Credential {
    Credential::new("sk-test-secret").expect("a credential")
}

fn ask(transport: &Scripted, origin: &str) -> Result<LookupOutcome, LookupError> {
    let provider = GatewayGenerationUsage::new(transport.clone());
    let credential = credential();
    let asked = asked();
    block_on(provider.lookup(LookupRequest {
        credential: &credential,
        team: None,
        origin,
        generation: &asked,
    }))
}

#[test]
fn a_lookup_names_the_generation_and_pays_with_the_credential_it_was_handed() {
    let transport = Scripted::answering(200, authoritative_body());
    let provider = GatewayGenerationUsage::new(transport.clone());
    let credential = credential();
    let asked = asked();
    let team = TeamName::new("team_abc123").expect("a printable team");

    let outcome = block_on(provider.lookup(LookupRequest {
        credential: &credential,
        team: Some(&team),
        origin: "https://ai-gateway.vercel.sh",
        generation: &asked,
    }))
    .expect("the gateway answers");

    let request = transport.only_request();
    assert_eq!(
        request.url,
        format!("https://ai-gateway.vercel.sh/v1/generation?id={ASKED}")
    );
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-test-secret")
    );
    assert_eq!(
        request.headers.get(TEAM_HEADER).map(String::as_str),
        Some("team_abc123")
    );
    assert_eq!(request.headers.get("user-agent").map(String::as_str), Some(USER_AGENT));

    let LookupOutcome::Found(record) = outcome else {
        panic!("an authoritative body is an account of the generation");
    };
    assert_eq!(record.model.as_str(), "rust/provider-model");
}

#[test]
fn a_request_billed_to_nobody_in_particular_names_no_team() {
    let transport = Scripted::answering(200, authoritative_body());

    ask(&transport, "https://ai-gateway.vercel.sh").expect("the gateway answers");

    assert!(!transport.only_request().headers.contains_key(TEAM_HEADER));
}

#[test]
fn a_gateway_trogonai_would_not_have_billed_is_never_even_asked() {
    let transport = Scripted::answering(200, authoritative_body());

    let outcome = ask(&transport, "https://gateway.evil.example").expect("no request is made");

    assert_eq!(outcome, LookupOutcome::Reject);
    transport.asked_nothing();
}

#[test]
fn a_gateway_started_for_a_test_on_this_machine_is_asked() {
    let transport = Scripted::answering(200, authoritative_body());

    ask(&transport, "http://127.0.0.1:3000").expect("the gateway answers");

    assert_eq!(
        transport.only_request().url,
        format!("http://127.0.0.1:3000/v1/generation?id={ASKED}")
    );
}

#[test]
fn a_caller_that_gave_up_is_told_so_rather_than_that_the_gateway_is_down() {
    let transport = Scripted::failing(|| HttpError::Cancelled);

    let error = ask(&transport, "https://ai-gateway.vercel.sh").expect_err("nothing answered");

    assert_eq!(error, LookupError::Cancelled);
}

#[test]
fn a_transport_that_failed_leaves_the_generation_askable() {
    let transport = Scripted::failing(|| HttpError::Timeout);

    let error = ask(&transport, "https://ai-gateway.vercel.sh").expect_err("nothing answered");

    assert_eq!(error, LookupError::Unavailable);
}

#[test]
fn a_status_the_gateway_answered_with_decides_what_happens_next() {
    for (code, expected) in [
        (404, LookupOutcome::Retry),
        (503, LookupOutcome::Retry),
        (401, LookupOutcome::PreservePending),
        (400, LookupOutcome::Reject),
    ] {
        let transport = Scripted::answering(code, "");
        let outcome = ask(&transport, "https://ai-gateway.vercel.sh").expect("a status");
        assert_eq!(outcome, expected, "status {code}");
    }
}

#[test]
fn a_body_that_is_not_an_account_of_the_generation_is_written_off() {
    let transport = Scripted::answering(200, r#"{"data":{"id":"nonsense"}}"#);

    let outcome = ask(&transport, "https://ai-gateway.vercel.sh").expect("a body arrived");

    assert_eq!(outcome, LookupOutcome::Reject);
}

#[test]
fn a_body_too_large_to_read_leaves_the_generation_askable_rather_than_writing_it_off() {
    let padding = "x".repeat(MAX_RESPONSE_BYTES);
    let transport = Scripted::answering(200, format!(r#"{{"padding":"{padding}"}}"#));

    let error = ask(&transport, "https://ai-gateway.vercel.sh").expect_err("nothing readable");

    assert_eq!(
        error,
        LookupError::Unavailable,
        "a truncated body would parse as nonsense and be rejected for good"
    );
}

#[test]
fn an_answer_that_is_not_ready_yet_is_asked_for_again() {
    for code in [404, 408, 425, 429, 500, 503] {
        assert_eq!(
            classify_status(HttpStatus::new(code)),
            LookupOutcome::Retry,
            "status {code}"
        );
    }
}

#[test]
fn a_lookup_nobody_authorized_leaves_the_generation_pending() {
    for code in [401, 403] {
        assert_eq!(
            classify_status(HttpStatus::new(code)),
            LookupOutcome::PreservePending,
            "status {code}"
        );
    }
}

#[test]
fn any_other_refusal_is_final() {
    for code in [400, 402, 409, 422] {
        assert_eq!(
            classify_status(HttpStatus::new(code)),
            LookupOutcome::Reject,
            "status {code}"
        );
    }
}

#[test]
fn the_authoritative_fields_are_read_off_a_real_response() {
    let record = parse_generation_record(&authoritative_body(), &asked()).expect("a record");
    assert_eq!(record.model.as_str(), "rust/provider-model");
    assert!((record.cost.amount() - 0.00123).abs() < 1e-12);
    assert_eq!(record.tokens.input(), 130);
    assert_eq!(record.tokens.output(), 50);
    assert_eq!(record.tokens.cache_read(), 20);
    assert_eq!(record.tokens.cache_write(), 10);
    assert_eq!(record.billable_web_search_calls, 2);
}

#[test]
fn cached_tokens_are_added_to_the_prompt_the_gateway_reported() {
    let body = format!(
        r#"{{"data":{{"id":"{ASKED}","total_cost":0.00340723,
            "created_at":"2026-07-28T05:27:02.000Z","model":"rust/provider-model",
            "native_tokens_prompt":11,"native_tokens_completion":4,
            "native_tokens_reasoning":3,"native_tokens_cached":15513,
            "native_tokens_cache_creation":0,"billable_web_search_calls":0}}}}"#
    );
    let record = parse_generation_record(&body, &asked()).expect("a record");
    assert_eq!(record.tokens.input(), 15524);
    assert_eq!(record.tokens.output(), 7);
    assert_eq!(record.tokens.cache_read(), 15513);
}

#[test]
fn an_account_of_a_different_generation_is_not_accepted_for_this_one() {
    let other = "gen_01ARZ3NDEKTSV4RRFFQ69G5FAW";
    let body = format!(
        r#"{{"data":{{"id":"{other}","total_cost":1,
            "created_at":"2026-05-22T00:00:00.000Z","model":"rust/provider-model",
            "native_tokens_prompt":1,"native_tokens_completion":1,
            "native_tokens_cached":0,"native_tokens_cache_creation":0,
            "billable_web_search_calls":0}}}}"#
    );
    assert_eq!(
        parse_generation_record(&body, &asked()),
        Err(RecordError::IdentityMismatch {
            asked: ASKED.to_owned(),
            found: other.to_owned(),
        })
    );
}

#[test]
fn a_negative_cost_is_not_an_account_of_anything() {
    let body = format!(
        r#"{{"data":{{"id":"{ASKED}","total_cost":-1,
            "created_at":"2026-05-22T00:00:00.000Z","model":"rust/provider-model",
            "native_tokens_prompt":1,"native_tokens_completion":1,
            "native_tokens_cached":0,"native_tokens_cache_creation":0,
            "billable_web_search_calls":0}}}}"#
    );
    assert_eq!(parse_generation_record(&body, &asked()), Err(RecordError::NotARecord));
}

#[test]
fn a_model_name_carrying_a_control_character_is_refused_before_it_is_shown() {
    let body = format!(r#"{{"data":{{"id":"{ASKED}","model":"rust/provider-model\ninjected"}}}}"#);
    assert_eq!(parse_generation_record(&body, &asked()), Err(RecordError::UnsafeModel));
}

#[test]
fn a_model_name_with_a_space_is_refused_so_it_cannot_read_as_two_names() {
    let body = format!(r#"{{"data":{{"id":"{ASKED}","model":"rust/provider-model extra"}}}}"#);
    assert_eq!(parse_generation_record(&body, &asked()), Err(RecordError::UnsafeModel));
}

#[test]
fn a_count_that_is_not_a_whole_number_is_not_a_count() {
    for value in ["-1", "1.5", "\"7\"", "true"] {
        let body = format!(
            r#"{{"data":{{"id":"{ASKED}","total_cost":1,
                "created_at":"2026-05-22T00:00:00.000Z","model":"rust/provider-model",
                "native_tokens_prompt":{value},"native_tokens_completion":1,
                "native_tokens_cached":0,"native_tokens_cache_creation":0,
                "billable_web_search_calls":0}}}}"#
        );
        assert_eq!(
            parse_generation_record(&body, &asked()),
            Err(RecordError::NotARecord),
            "prompt tokens of {value}"
        );
    }
}

#[test]
fn a_gateway_that_omitted_reasoning_tokens_still_answers_a_record() {
    let body = format!(
        r#"{{"data":{{"id":"{ASKED}","total_cost":1,
            "created_at":"2026-05-22T00:00:00.000Z","model":"rust/provider-model",
            "native_tokens_prompt":1,"native_tokens_completion":1,
            "native_tokens_reasoning":null,"native_tokens_cached":0,
            "native_tokens_cache_creation":0,"billable_web_search_calls":0}}}}"#
    );
    let record = parse_generation_record(&body, &asked()).expect("a record");
    assert_eq!(record.tokens.reasoning(), None);
    assert_eq!(record.tokens.output(), 1);
}

#[test]
fn nothing_that_is_not_a_record_is_read_as_one() {
    for body in ["", "{}", r#"{"data":{}}"#, r#"{"data":7}"#, "not json"] {
        assert!(parse_generation_record(body, &asked()).is_err(), "body {body:?}");
    }
}
