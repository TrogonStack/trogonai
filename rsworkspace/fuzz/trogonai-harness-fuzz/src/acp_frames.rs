//! ACP framing properties: a written frame is one parseable line carrying what
//! the caller wrote, and a stream reads back the same lines however the source
//! cuts it.

use crate::generated::Text;
use arbitrary::Arbitrary;
use serde_json::{Map, Number, Value};
use trogonai_harness_acp::jsonrpc::{
    ByteSource, FrameSink, LineRead, Reader, RequestId, RpcError, Writer, error_code, parse_message,
};

#[derive(Debug, Clone, Arbitrary)]
pub enum Json {
    Null,
    Bool(bool),
    Number(i32),
    Text(Text),
    List(Vec<Json>),
    Object(Vec<Json>),
}

impl Json {
    fn value(&self, depth: u8) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(flag) => Value::Bool(*flag),
            Self::Number(number) => Value::Number(Number::from(*number)),
            Self::Text(text) => Value::String(text.render()),
            Self::List(items) if depth < 3 => {
                Value::Array(items.iter().take(4).map(|item| item.value(depth + 1)).collect())
            }
            Self::Object(items) if depth < 3 => {
                let mut map = Map::new();
                for (index, item) in items.iter().take(4).enumerate() {
                    map.insert(format!("k{index}"), item.value(depth + 1));
                }
                Value::Object(map)
            }
            Self::List(_) | Self::Object(_) => Value::Null,
        }
    }
}

#[derive(Debug, Clone, Arbitrary)]
pub enum Id {
    Integer(i64),
    Text(Text),
    Null,
}

impl Id {
    fn request_id(&self) -> RequestId {
        match self {
            Self::Integer(number) => RequestId::Integer(*number),
            Self::Text(text) => RequestId::Text(text.render()),
            Self::Null => RequestId::Null,
        }
    }
}

#[derive(Debug, Clone, Copy, Arbitrary)]
pub enum Kind {
    Request,
    Notification,
    Response,
    Failure,
}

#[derive(Debug, Clone, Arbitrary)]
pub struct Frame {
    kind: Kind,
    text: Text,
    json: Json,
    id: Id,
}

#[derive(Debug, Clone, Arbitrary)]
pub struct Stream {
    parts: Vec<(bool, u8)>,
    chunks: u8,
}

#[derive(Debug, Clone, Arbitrary)]
pub enum Input {
    Frame(Frame),
    Stream(Stream),
}

#[derive(Default)]
struct Sink(String);

impl FrameSink for Sink {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        self.0.push_str(frame);
        Ok(())
    }
}

/// One frame is one line of JSON that carries what the caller wrote and that
/// the server's own parser reads back.
pub fn written_frame_is_one_line_carrying_what_was_written(input: &Frame) {
    let text = input.text.render();
    let params = input.json.value(0);
    let id = input.id.request_id();
    let mut writer = Writer::new(Sink::default());
    let written = match input.kind {
        Kind::Request => writer.write_request(&id, &text, &params),
        Kind::Notification => writer.write_notification(&text, &params),
        Kind::Response => writer.write_response(Some(&id), &params),
        Kind::Failure => writer.write_error(Some(&id), &RpcError::new(error_code::INVALID_PARAMS, text.clone())),
    };
    written.expect("a sink that keeps every frame");
    let frame = writer.into_sink().0;

    assert!(frame.ends_with('\n') && frame.matches('\n').count() == 1);
    let parsed: Value = serde_json::from_str(&frame[..frame.len() - 1]).expect("a frame that is JSON");
    assert_eq!(parsed["jsonrpc"], "2.0");
    if !matches!(input.kind, Kind::Notification) {
        let expected = match &id {
            RequestId::Integer(number) => Value::from(*number),
            RequestId::Text(text) => Value::from(text.as_str()),
            RequestId::Null => Value::Null,
        };
        assert_eq!(parsed["id"], expected);
    }
    match input.kind {
        Kind::Request | Kind::Notification => {
            assert_eq!(parsed["method"], text.as_str());
            assert_eq!(parsed["params"], params);
        }
        Kind::Response => assert_eq!(parsed["result"], params),
        Kind::Failure => assert_eq!(parsed["error"]["message"], text.as_str()),
    }

    if matches!(input.kind, Kind::Response | Kind::Failure) || !text.is_empty() {
        let message = parse_message(&frame.as_bytes()[..frame.len() - 1]).expect("a frame this server parses");
        if matches!(input.kind, Kind::Request | Kind::Notification) {
            assert_eq!(message.method, text);
        } else {
            assert!(message.is_response());
        }
    }
}

struct ChunkedSource<'a> {
    bytes: &'a [u8],
    max_chunk: usize,
}

impl ByteSource for ChunkedSource<'_> {
    fn read(&mut self, destination: &mut [u8]) -> usize {
        let count = self.bytes.len().min(destination.len()).min(self.max_chunk);
        destination[..count].copy_from_slice(&self.bytes[..count]);
        self.bytes = &self.bytes[count..];
        count
    }
}

/// A line ends at a newline, an empty line is skipped, and a final line
/// without a newline is dropped, however the source cuts the bytes.
pub fn lines_read_the_same_however_the_source_cuts_them(input: &Stream) {
    let mut stream = Vec::new();
    for (newline, length) in input.parts.iter().take(17) {
        if *newline {
            stream.push(b'\n');
        } else {
            stream.extend((0..length % 41).map(|offset| b'a' + offset % 26));
        }
    }
    let mut expected: Vec<&[u8]> = stream.split(|byte| *byte == b'\n').collect();
    expected.pop();
    expected.retain(|line| !line.is_empty());

    for max_chunk in [stream.len() + 1, usize::from(input.chunks % 64) + 1] {
        let mut reader = Reader::new(ChunkedSource {
            bytes: &stream,
            max_chunk,
        });
        for line in &expected {
            assert_eq!(reader.read_line(), Some(LineRead::Line(line.to_vec())));
        }
        assert_eq!(reader.read_line(), None);
    }
}

pub fn check(input: &Input) {
    match input {
        Input::Frame(frame) => written_frame_is_one_line_carrying_what_was_written(frame),
        Input::Stream(stream) => lines_read_the_same_however_the_source_cuts_them(stream),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_params_value_with_line_breaks_stays_on_one_line() {
        for kind in [Kind::Request, Kind::Notification, Kind::Response, Kind::Failure] {
            written_frame_is_one_line_carrying_what_was_written(&Frame {
                kind,
                text: Text(vec![5, 6, 18, 1, 4]),
                json: Json::Object(vec![
                    Json::Text(Text(vec![5, 18, 0])),
                    Json::List(vec![Json::Number(-3)]),
                ]),
                id: Id::Text(Text(vec![5])),
            });
        }
    }

    #[test]
    fn blank_lines_and_an_unterminated_tail_are_dropped() {
        lines_read_the_same_however_the_source_cuts_them(&Stream {
            parts: vec![(false, 3), (true, 0), (true, 0), (false, 9), (true, 0), (false, 5)],
            chunks: 2,
        });
    }

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("acp_frames", check);
    }
}
