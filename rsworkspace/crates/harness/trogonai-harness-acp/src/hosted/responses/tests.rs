#![allow(clippy::expect_used)]

use serde_json::json;

use super::*;

fn call() -> Value {
    json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"{}"})
}

#[test]
fn only_complete_successful_output_can_supply_a_checkpoint() {
    let valid = json!({"id":"resp_1","status":"completed","store":true,"output":[call()]});
    let mut observed = None;
    let sent = events(valid.clone(), |response| {
        observed = Some(response.expect("success").clone())
    })
    .expect("complete");
    assert_eq!(observed, Some(valid));
    let frames: Vec<Value> = sent
        .split_terminator("\n\n")
        .map(|frame| serde_json::from_str(frame.strip_prefix("data: ").expect("SSE data")).expect("JSON frame"))
        .collect();
    let mut started = call();
    started["arguments"] = json!("");
    assert_eq!(
        frames,
        [
            json!({"type":"response.output_item.added","output_index":0,"item":started}),
            json!({"type":"response.output_item.done","output_index":0,"item":call()}),
            json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","store":true,"output":[]}}),
        ]
    );
}

#[test]
fn malformed_or_unfinished_batches_are_never_announced() {
    let mut duplicate = call();
    duplicate["id"] = json!("fc_2");
    for invalid in [
        json!({"id":"resp_1","status":"in_progress","output":[call()]}),
        json!({"id":"resp_1","status":"failed","output":[call()]}),
        json!({"id":"resp_1","status":"failed","error":{"code":"server_error","message":"private detail"},"output":null}),
        json!({"id":"resp_1","status":"failed","error":{"code":"server_error","message":"private detail"},"output":[],"incomplete_details":{}}),
        json!({"id":"resp_1","status":"completed","output":[call(),duplicate]}),
        json!({"id":"resp_1","status":"completed","output":[call(),{"type":"unknown","id":"unknown"}]}),
        json!({"id":"resp_1","status":"completed","output":[call()],"error":{"message":"failed"}}),
        json!({"id":"resp_1","status":"completed","output":[call()],"incomplete_details":{}}),
        json!({"id":"resp_1","status":"completed","output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"lookup","arguments":"[]"}]}),
    ] {
        let mut observed = false;
        assert!(events(invalid, |_| observed = true).is_none());
        assert!(!observed);
    }
    let mut observed = false;
    let incomplete = json!({"id":"resp_1","status":"incomplete","output":[call()]});
    let sent = events(incomplete, |_| observed = true).expect("terminal");
    assert!(!observed);
    assert!(!sent.contains("function_call"));
    let mut failure = None;
    let failed =
        json!({"id":"resp_1","status":"failed","output":[call()],"error":{"code":"server_error","message":"failed"}});
    let sent = events(failed, |result| failure = result.err()).expect("terminal");
    assert_eq!(failure, Some(ProviderFailure::ProviderError));
    assert!(!sent.contains("function_call"));
}

struct Proxy {
    status: u16,
    body: &'static str,
    drop_stream: bool,
}

#[async_trait::async_trait]
impl HttpTransport for Proxy {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let body: Value = serde_json::from_slice(request.body.as_deref().expect("request body")).expect("JSON");
        assert_eq!(
            body,
            json!({"stream":false,"store":true,"previous_response_id":"resp_previous","input":["next"]})
        );
        assert_eq!(request.headers["accept"], "application/json");
        assert!(!request.headers.contains_key("content-length"));
        let mut chunks = vec![Ok(self.body.into())];
        if self.drop_stream {
            chunks.push(Err(HttpError::Transport {
                message: "lost transport".into(),
                possibly_delivered: false,
            }));
        }
        Ok(HttpResponse {
            status: self.status,
            headers: Default::default(),
            body: Box::pin(stream::iter(chunks)),
        })
    }
}

#[test]
fn truncated_body_is_uncertain_and_http_errors_pass_through() {
    let request = HttpRequest::post_json(
        "http://127.0.0.1:1234/v1/responses",
        json!({"stream":true,"store":true,"previous_response_id":"resp_previous","input":["next"]}).to_string(),
    )
    .header("content-length", "123");
    let mut observed = false;
    let proxy = Proxy {
        status: 200,
        body: r#"{"id":"resp_1","status":"completed","output":[{"type":"message","role":"assistant","id":"m","content":[{"type":"output_text","text":"ok"}]}]}"#,
        drop_stream: true,
    };
    let result = futures_executor::block_on(send(&proxy, request.clone(), ResponseCompletion::default(), |_| {
        observed = true
    }));
    assert!(matches!(
        result,
        Err(HttpError::Transport {
            possibly_delivered: true,
            ..
        })
    ));
    let rejected = Proxy {
        status: 404,
        body: r#"{"error":{"code":"previous_response_not_found"}}"#,
        drop_stream: false,
    };
    let mut response = futures_executor::block_on(send(&rejected, request, ResponseCompletion::default(), |_| {
        observed = true
    }))
    .expect("HTTP error");
    assert_eq!(response.status, 404);
    let body = futures_executor::block_on(response.body.next())
        .expect("body")
        .expect("response");
    assert_eq!(body.as_ref(), rejected.body.as_bytes());
    assert!(!observed);
}

#[test]
fn a_spoken_lead_stays_before_the_call_and_is_not_duplicated() {
    let lead = json!({"type":"message","role":"assistant","id":"msg_first",
        "content":[{"type":"output_text","text":"Checking now."}]});
    let result = json!({"id":"resp_first","status":"completed","output":[lead,call()]});
    let stream = events(result, |_| {}).expect("mixed answer");
    assert_eq!(stream.matches("Checking now.").count(), 1);
    assert!(
        stream.find("Checking now.").expect("spoken lead")
            < stream.find("response.output_item.added").expect("tool start")
    );
}
