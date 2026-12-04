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
