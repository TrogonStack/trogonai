use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures_executor::block_on;
use futures_util::stream;
use trogonai_harness_contracts::provider::{RequestOptions, ToolChoice, ToolSelection, VerifiedImages};
use trogonai_harness_host::Timer;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{Message, ModelId};

use super::*;

const PARTIAL: &[u8] = b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\"}}]}\n\n";

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }
}

fn request() -> RequestData {
    RequestData {
        model: ModelId::new("model").expect("model"),
        instructions: Vec::new(),
        messages: vec![Message::user("hello")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn decode(chunks: Vec<Result<Bytes, HttpError>>) -> Vec<Result<StreamEvent, ChatStreamError>> {
    let timing = ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer));
    let events = decode_body(
        Box::pin(stream::iter(chunks)),
        &request(),
        Limits::default(),
        CancelToken::new(),
        timing,
        None,
        None,
    )
    .expect("a decodable request");
    block_on(events.collect())
}

fn dropped() -> Result<Bytes, HttpError> {
    Err(HttpError::Transport {
        message: "connection reset".to_owned(),
        possibly_delivered: false,
    })
}

fn assert_possibly_delivered(event: Option<&Result<StreamEvent, ChatStreamError>>) {
    assert!(
        matches!(
            event,
            Some(Err(ChatStreamError::Transport(HttpError::Transport {
                message,
                possibly_delivered: true,
            }))) if message == "connection reset"
        ),
        "{event:?}"
    );
}

#[test]
fn a_body_that_breaks_after_the_response_head_may_have_been_served() {
    let events = decode(vec![dropped()]);
    assert_eq!(events.len(), 1);
    assert_possibly_delivered(events.first());

    let events = decode(vec![Ok(Bytes::from_static(PARTIAL)), dropped()]);
    assert!(matches!(events.first(), Some(Ok(StreamEvent::Content(text))) if text == "first"));
    assert_possibly_delivered(events.last());
}

#[test]
fn a_cancelled_body_stays_cancelled() {
    let events = decode(vec![Ok(Bytes::from_static(PARTIAL)), Err(HttpError::Cancelled)]);
    assert!(matches!(
        events.last(),
        Some(Err(ChatStreamError::Transport(HttpError::Cancelled)))
    ));
}
