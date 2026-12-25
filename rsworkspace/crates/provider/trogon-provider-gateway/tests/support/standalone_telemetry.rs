//! Inspect only the standalone gateway scope at the OTLP boundary.
use super::*;
use axum::{Json, Router, extract::State, routing::post};
use std::sync::Mutex;

#[derive(Clone, Default)]
pub(super) struct Captured(Arc<Mutex<Vec<Value>>>);

async fn collect_spans(State(capture): State<Captured>, Json(batch): Json<Value>) -> Json<Value> {
    for group in batch["resourceSpans"].as_array().unwrap() {
        for scope in group["scopeSpans"].as_array().unwrap() {
            if scope["scope"]["name"] == "trogonai.llm.gateway" {
                let spans = scope["spans"].as_array().unwrap();
                capture.0.lock().unwrap().extend(spans.iter().cloned());
            }
        }
    }
    Json(serde_json::json!({}))
}

pub(super) fn collect(listener: TcpListener) -> (JoinHandle<()>, Captured) {
    let captured = Captured::default();
    let sink = Router::new()
        .route("/v1/traces", post(collect_spans))
        .fallback(post(|_: axum::body::Bytes| async { Json(serde_json::json!({})) }))
        .with_state(captured.clone());
    let task = tokio::spawn(async move { axum::serve(listener, sink).await.unwrap() });
    (task, captured)
}

fn attribute<'a>(span: &'a Value, name: &str) -> Option<&'a Value> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|attr| attr["key"] == name)
        .map(|attr| &attr["value"])
}

impl Captured {
    pub(super) fn assert_responses(&self) {
        let spans = self.0.lock().unwrap();
        // Ordinary streams span a restart. Two more requests opt into receipts. Invalid credentials,
        // connection pins, model and stale revision must stop at HTTP.
        let requests: Vec<_> = spans.iter().filter(|s| s["name"] == "POST /v1/responses").collect();
        assert_eq!(requests.len(), 9);
        let chats: Vec<_> = spans.iter().filter(|s| s["name"] == "chat gpt-6.3-astra").collect();
        assert_eq!(chats.len(), 4);
        let mut interrupted = 0;
        let mut empty = 0;
        assert!(!serde_json::to_string(&*spans).unwrap().contains("refund order 42"));
        for server in requests {
            let status = &attribute(server, "http.response.status_code").unwrap()["intValue"];
            let children: Vec<_> = chats
                .iter()
                .filter(|s| s["traceId"] == server["traceId"] && s["parentSpanId"] == server["spanId"])
                .collect();
            if status == "200" || status == "502" {
                assert_eq!(children.len(), 1);
                let child = children[0];
                let outcome = &attribute(child, "trogonai.stream.outcome").unwrap()["stringValue"];
                if outcome == "interrupted" {
                    assert_eq!(status, "502");
                    interrupted += 1;
                } else {
                    assert_eq!(status, "200");
                    assert_eq!(outcome, "completed");
                }
                assert_eq!(attribute(child, "gen_ai.request.stream").unwrap()["boolValue"], true);
                if attribute(child, "gen_ai.response.time_to_first_chunk").is_none() {
                    empty += 1;
                }
            } else {
                assert!(status == "401" || status == "403");
                assert!(children.is_empty());
                assert!(attribute(server, "error.type").is_none());
            }
        }
        assert_eq!(interrupted, 1);
        assert_eq!(empty, 2);
    }
}
