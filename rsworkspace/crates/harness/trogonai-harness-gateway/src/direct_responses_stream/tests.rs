use std::pin::pin;

use futures_executor::block_on;
use trogonai_harness_host::cancel::CancelToken;

use super::*;

#[test]
fn a_direct_responses_body_emits_text_and_a_terminal_event() {
    let sse = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"output_index\":1,\"delta\":\"hello\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n"
    );
    let chunks = sse
        .as_bytes()
        .chunks(11)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
        .collect::<Vec<_>>();
    let body: ResponseBody = Box::pin(futures_util::stream::iter(chunks));
    let cancel = CancelToken::new();
    let mut stream = pin!(decode_responses_stream(
        body,
        cancel,
        StreamLimits::default(),
        1024,
        None,
        None,
        None,
    ));
    let events: Vec<_> = block_on(stream.as_mut().collect());
    assert!(events.iter().any(|event| matches!(
        event,
        Ok(StreamEvent::Content(content)) if content == "hello"
    )));
    assert!(events.iter().any(|event| matches!(event, Ok(StreamEvent::Finished(_)))));
}

#[test]
fn a_body_that_breaks_after_the_response_head_may_have_been_served() {
    let partial = Bytes::from_static(
        b"data: {\"type\":\"response.output_text.delta\",\"output_index\":1,\"delta\":\"hello\"}\n\n",
    );
    for prefix in [None, Some(partial)] {
        let chunks = prefix.into_iter().map(Ok).chain([Err(HttpError::Transport {
            message: "connection reset".to_owned(),
            possibly_delivered: false,
        })]);
        let body: ResponseBody = Box::pin(futures_util::stream::iter(chunks.collect::<Vec<_>>()));
        let events: Vec<_> = block_on(
            decode_responses_stream(
                body,
                CancelToken::new(),
                StreamLimits::default(),
                1024,
                None,
                None,
                None,
            )
            .collect(),
        );
        assert!(
            matches!(
                events.last(),
                Some(Err(ProviderError::Transport { failure, .. }))
                    if failure.delivery == Delivery::PossiblySent
                        && failure.cause == NetworkFailureCause::TransportInterrupted
            ),
            "{events:?}"
        );
    }
}

#[test]
fn a_missing_model_behind_a_server_error_is_not_sent_again() {
    let missing = r#"{"error":{"code":"model_not_found","message":"no such model"}}"#;
    for status in [500, 502, 503, 504] {
        assert!(matches!(
            provider_error_for_response(HttpStatus::new(status), missing),
            ProviderError::BadRequest(detail) if detail.contains("model_not_found")
        ));
        assert!(matches!(
            provider_error_for_response(HttpStatus::new(status), r#"{"error":{"code":"upstream_error"}}"#),
            ProviderError::Upstream { status: 502, .. }
        ));
    }
    for status in [401, 403] {
        assert!(matches!(
            provider_error_for_response(HttpStatus::new(status), missing),
            ProviderError::Unauthorized(_)
        ));
    }
}

#[test]
fn a_request_too_large_stays_readable_as_one() {
    for detail in ["", "payload rejected", r#"{"error":{"message":"too big"}}"#] {
        for error in [
            provider_error_for_response(HttpStatus::new(413), detail),
            provider_error_for_failure(StreamFailureKind::RequestTooLarge, detail.to_owned()),
        ] {
            let ProviderError::BadRequest(refusal) = error else {
                panic!("expected a bad request, got {error:?}");
            };
            let rendered = refusal.strip_prefix("API request failed · ").unwrap_or(&refusal);
            assert!(rendered.starts_with("HTTP 413"), "{refusal}");
        }
    }
    let coded = r#"{"type":"error","error":{"type":"request_too_large","message":"too big"}}"#;
    assert!(matches!(
        provider_error_for_failure(StreamFailureKind::RequestTooLarge, coded.to_owned()),
        ProviderError::BadRequest(refusal) if refusal == coded
    ));
}
