#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(serde_json_macro, reason = "The tests build exact JSON-RPC frame shapes.")
)]

use futures_executor::block_on;
use serde_json::json;

use super::*;

/// A source that hands over at most a few bytes at a time, the way a pipe
/// does when the writer is slower than the reader.
struct ChunkedSource {
    bytes: &'static [u8],
    offset: usize,
    max_chunk: usize,
}

impl ChunkedSource {
    fn new(bytes: &'static str, max_chunk: usize) -> Self {
        Self {
            bytes: bytes.as_bytes(),
            offset: 0,
            max_chunk,
        }
    }
}

impl ByteSource for ChunkedSource {
    fn read(&mut self, destination: &mut [u8]) -> usize {
        let remaining = self.bytes.len() - self.offset;
        let count = remaining.min(destination.len()).min(self.max_chunk);
        destination[..count].copy_from_slice(&self.bytes[self.offset..self.offset + count]);
        self.offset += count;
        count
    }
}

struct AsyncChunkedSource(ChunkedSource);

#[async_trait(?Send)]
impl AsyncByteSource for AsyncChunkedSource {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        self.0.read(destination)
    }
}

/// A sink that keeps what it was sent.
#[derive(Default)]
struct Collected {
    frames: Vec<String>,
}

impl FrameSink for Collected {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        self.frames.push(frame.to_owned());
        Ok(())
    }
}

#[test]
fn a_frame_split_across_reads_is_assembled_whole() {
    let mut reader = Reader::new(ChunkedSource::new("12345678\n", 2));

    assert_eq!(
        reader.read_line_with_limit(8),
        Some(LineRead::Line(b"12345678".to_vec())),
        "a frame exactly at the limit fits, however many reads it took"
    );
}

#[test]
fn an_async_source_uses_the_same_framing_and_limits() {
    let mut reader = Reader::new(AsyncChunkedSource(ChunkedSource::new("\nfirst\nsecond\n", 2)));

    assert_eq!(
        block_on(reader.read_line_async()),
        Some(LineRead::Line(b"first".to_vec()))
    );
    assert_eq!(
        block_on(reader.read_line_async()),
        Some(LineRead::Line(b"second".to_vec()))
    );
    assert_eq!(block_on(reader.read_line_async()), None);
}

#[test]
fn an_oversized_frame_is_discarded_and_the_next_one_still_arrives() {
    let mut reader = Reader::new(ChunkedSource::new("123456789\nok\n", 2));

    assert_eq!(
        reader.read_line_with_limit(8),
        Some(LineRead::Overflow),
        "one byte over the limit is refused rather than truncated"
    );
    assert_eq!(
        reader.read_line_with_limit(8),
        Some(LineRead::Line(b"ok".to_vec())),
        "the reader resumes at the frame after the one it discarded"
    );
}

#[test]
fn a_blank_line_between_frames_is_not_a_frame() {
    let mut reader = Reader::new(ChunkedSource::new("\n\nafter\n", 64));

    assert_eq!(
        reader.read_line(),
        Some(LineRead::Line(b"after".to_vec())),
        "padding a stream with blank lines does not produce empty frames"
    );
    assert_eq!(reader.read_line(), None, "and then the source is done");
}

#[test]
fn an_unterminated_oversized_frame_still_reports_overflow_at_end_of_input() {
    let mut reader = Reader::new(ChunkedSource::new("123456789", 2));

    assert_eq!(
        reader.read_line_with_limit(8),
        Some(LineRead::Overflow),
        "a frame that overran and then simply stopped is still an overflow"
    );
}

#[test]
fn a_request_carries_its_id_and_method() {
    let message =
        parse_message(br#"{"jsonrpc":"2.0","id":7,"method":"session/new"}"#).expect("a well formed request parses");

    assert_eq!(message.id, Some(RequestId::Integer(7)));
    assert_eq!(message.method, "session/new");
    assert!(!message.is_response(), "an ask is not an answer");
}

#[test]
fn an_answer_names_no_method() {
    let message = parse_message(br#"{"jsonrpc":"2.0","id":"a","result":{}}"#).expect("a well formed response parses");

    assert!(message.is_response());
    assert_eq!(message.id, Some(RequestId::Text("a".to_owned())));
}

#[test]
fn a_frame_that_both_succeeded_and_failed_is_refused() {
    assert_eq!(
        parse_message(br#"{"id":1,"result":{},"error":{}}"#),
        Err(ParseFailureError::NotAMessage),
        "one answer cannot say both things"
    );
}

#[test]
fn a_frame_that_asks_and_answers_at_once_is_refused() {
    assert_eq!(
        parse_message(br#"{"id":1,"method":"m","result":{}}"#),
        Err(ParseFailureError::NotAMessage),
        "a frame is an ask or an answer, never both"
    );
}

#[test]
fn a_frame_with_neither_a_method_nor_an_answer_is_refused() {
    assert_eq!(parse_message(br#"{"id":1}"#), Err(ParseFailureError::NotAMessage));
}

#[test]
fn bytes_that_are_not_json_are_told_apart_from_json_that_is_not_a_message() {
    assert_eq!(parse_message(b"not json"), Err(ParseFailureError::NotJson));
    assert_eq!(parse_message(b"[]"), Err(ParseFailureError::NotAMessage));
    assert_eq!(
        ParseFailureError::NotJson.code(),
        error_code::PARSE_ERROR,
        "each reaches the caller under its own code"
    );
    assert_eq!(ParseFailureError::NotAMessage.code(), error_code::INVALID_REQUEST);
}

#[test]
fn every_frame_shape_is_one_line_ending_in_a_newline() {
    let mut writer = Writer::new(Collected::default());
    let params = json!({"a": 1});

    writer
        .write_response(Some(&RequestId::Integer(1)), &json!({}))
        .expect("the sink accepts it");
    writer
        .write_error(None, &RpcError::new(error_code::METHOD_NOT_FOUND, "no such method"))
        .expect("the sink accepts it");
    writer
        .write_notification("session/update", &params)
        .expect("the sink accepts it");
    writer
        .write_request(&RequestId::Text("x".to_owned()), "fs/read", &params)
        .expect("the sink accepts it");

    assert_eq!(
        writer.into_sink().frames,
        vec![
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32601,\"message\":\"no such method\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"a\":1}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"x\",\"method\":\"fs/read\",\"params\":{\"a\":1}}\n",
        ],
        "a frame carrying a raw newline would be two frames by the time it is read"
    );
}

#[test]
fn a_capability_rejection_carries_escaped_typed_data_after_the_message() {
    let mut writer = Writer::new(Collected::default());

    writer
        .write_error(
            Some(&RequestId::Integer(7)),
            &RpcError::unsupported(
                "Unsupported effort",
                CapabilityRejection {
                    model: trogonai_harness_types::ModelId::new("provider/quoted\"model").expect("model"),
                    capability: ModelCapability::Effort,
                },
            ),
        )
        .expect("the sink accepts it");

    assert_eq!(
        writer.into_sink().frames,
        vec![
            "{\"jsonrpc\":\"2.0\",\"id\":7,\"error\":{\"code\":-32602,\"message\":\"Unsupported effort\",\"data\":{\"code\":\"MODEL_UNSUPPORTED_EFFORT\",\"model\":\"provider/quoted\\\"model\",\"capability\":\"effort\"}}}\n",
        ]
    );
}

#[test]
fn a_session_store_failure_keeps_its_message_and_adds_a_code_and_reason() {
    let mut writer = Writer::new(Collected::default());

    writer
        .write_error(
            Some(&RequestId::Integer(2)),
            &RpcError::session_store("Failed to create session", SessionStoreFailure::Unavailable),
        )
        .expect("the sink accepts it");

    assert_eq!(
        writer.into_sink().frames,
        vec![
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32603,\"message\":\"Failed to create session\",\"data\":{\"code\":\"SESSION_STORE_UNAVAILABLE\",\"reason\":\"no session store is available: the host granted none, or it did not answer\"}}}\n",
        ]
    );
}

#[test]
fn a_provider_failure_is_written_with_a_code_a_client_can_act_on() {
    let mut writer = Writer::new(Collected::default());

    writer
        .write_error(
            Some(&RequestId::Integer(3)),
            &RpcError::provider_failure(ProviderFailure::StreamInterrupted),
        )
        .expect("the sink accepts it");

    assert_eq!(
        writer.into_sink().frames,
        vec![
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{\"code\":-32603,\"message\":\"The turn could not complete: the model provider's answer stopped arriving partway through.\",\"data\":{\"code\":\"PROVIDER_STREAM_INTERRUPTED\",\"reason\":\"the model provider's answer stopped arriving partway through\"}}}\n",
        ]
    );
}

#[test]
fn a_message_with_no_id_at_all_is_written_as_null() {
    let mut writer = Writer::new(Collected::default());

    writer
        .write_error(Some(&RequestId::Null), &RpcError::new(error_code::PARSE_ERROR, "bad"))
        .expect("the sink accepts it");

    assert!(
        writer.into_sink().frames[0].starts_with("{\"jsonrpc\":\"2.0\",\"id\":null,"),
        "an explicit null id and an absent id are written the same way"
    );
}

#[test]
fn hosted_errors_bound_receipts_without_losing_the_failure_or_repeating_batches() {
    let oversized = "x".repeat(FRAME_RESOURCE_BYTE_LIMIT);
    let provider = RpcError::provider_failure(ProviderFailure::RateLimited).with_hosted(json!({
        "calls":[oversized],
        "toolBatches":[[{"toolCallId":"sent","outcome":"succeeded"}]],
        "receivedMessageIds":["seen"],
        "pendingMessageIds":["later"],
        "history":[{"text":"private"}]
    }));
    let data = provider.data.expect("error data").to_value();
    assert_eq!(data["code"], "PROVIDER_RATE_LIMITED");
    assert_eq!(data["hosted"]["metadataUnavailable"], "frame_limit");
    assert_eq!(data["hosted"]["toolBatches"][0][0]["outcome"], "succeeded");
    assert_eq!(data["hosted"]["receivedMessageIds"], json!(["seen"]));
    assert_eq!(data["hosted"]["pendingMessageIds"], json!(["later"]));
    assert!(data["hosted"].get("calls").is_none());
    assert!(data["hosted"].get("history").is_none());

    let tool_call_id = "sent\n\"quoted\"\\";
    let unknown = RpcError {
        code: error_code::INTERNAL_ERROR,
        message: "reconcile".into(),
        data: Some(ErrorData::ToolOutcomeUnknown {
            tool_call_id: tool_call_id.into(),
            batches: json!([[oversized]]),
        }),
    }
    .with_hosted(json!({}))
    .with_hosted(json!({"toolBatches":[[]], "receivedMessageIds":["seen"]}));
    let data = unknown.data.expect("error data").to_value();
    assert_eq!(data["code"], "TOOL_OUTCOME_UNKNOWN");
    assert_eq!(data["toolCallId"], tool_call_id);
    assert_eq!(data["hosted"]["metadataUnavailable"], "frame_limit");
    assert_eq!(data["hosted"]["receivedMessageIds"], json!(["seen"]));
    assert!(data.get("toolBatches").is_none());
    assert!(data["hosted"].get("toolBatches").is_none());
}
