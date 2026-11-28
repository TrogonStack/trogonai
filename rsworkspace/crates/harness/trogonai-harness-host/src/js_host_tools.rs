//! Host tool execution by asking the JavaScript embedder.
//!
//! There is no native tool runtime inside a WebAssembly module, so host tools
//! are delegated to the embedder through a fixed-size bridge buffer and, when
//! the answer carries images, a follow-up read/release protocol.

use serde_json::Value;
use trogonai_harness_types::ToolImage;

use crate::cancel::CancelToken;

/// Largest payload the embedder bridge accepts in one write.
pub const BRIDGE_MAX_RESULT_BYTES: usize = 64 * 1024;

/// Largest cumulative encoded image payload accepted from one host tool answer.
pub const MAX_RESULT_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Largest base64 image payload accepted from one content block.
pub const MAX_ENCODED_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Most images accepted from one host tool answer.
pub const MAX_TOOL_IMAGES: usize = 8;

/// Raw return codes from [`ToolsHost::call_tool`].
pub mod raw {
    /// The embedder stopped because cancellation was observed.
    pub const CANCELLED: i32 = -2;
    /// The configured result limit was exceeded on the embedder side.
    pub const LIMIT_EXCEEDED: i32 = -3;
}

/// Status bytes written by the embedder beside the bridge buffer.
pub mod status {
    /// Plain success text.
    pub const SUCCESS: u8 = 0;
    /// Plain failure text.
    pub const FAILURE: u8 = 1;
    /// JSON rich result with images.
    pub const RICH: u8 = 2;
    /// JSON rich result flagged as an error.
    pub const RICH_ERROR: u8 = 3;
}

/// What the embedder is asked when the runtime runs a host tool.
pub trait ToolsHost {
    /// Runs one host tool and writes its answer into `output`, setting `status`.
    ///
    /// Returns the number of bytes written, or a negative error code from
    /// [`raw`].
    fn call_tool(&self, name: &str, arguments_json: &str, output: &mut [u8], status: &mut u8) -> i32;

    /// Reads additional result bytes after a bridge overflow.
    fn read_result(&self, offset: usize, output: &mut [u8]) -> i32;

    /// Releases any follow-up result storage held by the embedder.
    fn release_result(&self);
}

/// Why a host tool call stopped before a result was built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("host tool call cancelled")]
pub struct HostToolCallCancelled;

/// What came back from the embedder for one host tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostToolCallOutcome {
    /// Plain success text for the model.
    Success(String),
    /// Plain failure text for the model.
    Failure(String),
    /// Text plus images parsed from the embedder's JSON envelope.
    Rich {
        /// Body text prepared for the model.
        text: String,
        /// Supported images extracted from the envelope.
        images: Vec<ToolImage>,
        /// Whether the embedder marked the rich result as an error.
        is_error: bool,
    },
}

/// Delegates host tool execution to the JavaScript embedder.
#[derive(Debug, Clone, Copy, Default)]
pub struct JsHostTools<H> {
    host: H,
}

impl<H: ToolsHost> JsHostTools<H> {
    /// Builds a caller around this embedder.
    pub const fn new(host: H) -> Self {
        Self { host }
    }

    /// Runs one host tool through the embedder bridge.
    ///
    /// The type parameter is that substitution here, so the tests that pin cancellation,
    /// overflow reads and rich envelopes run against the same code the boundary calls.
    ///
    /// # Errors
    ///
    /// Returns [`HostToolCallCancelled`] when the caller or embedder cancelled
    /// the call before a result was returned.
    pub fn call(
        &self,
        name: &str,
        arguments_json: &str,
        max_result_bytes: usize,
        cancel: Option<&CancelToken>,
    ) -> Result<HostToolCallOutcome, HostToolCallCancelled> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(HostToolCallCancelled);
        }

        let cap = max_result_bytes.min(BRIDGE_MAX_RESULT_BYTES);
        if cap == 0 {
            return Ok(HostToolCallOutcome::Failure(
                "Host tool result limit is zero".to_owned(),
            ));
        }

        let mut output = vec![0u8; cap];
        let mut bridge_status = 0u8;
        let raw = self
            .host
            .call_tool(name, arguments_json, &mut output, &mut bridge_status);

        if raw == raw::CANCELLED {
            if let Some(token) = cancel {
                token.cancel();
            }
            return Err(HostToolCallCancelled);
        }

        if raw < 0 {
            let message = match raw {
                raw::LIMIT_EXCEEDED => "Host tool result exceeded the configured limit",
                _ => "Host tool failed",
            };
            return Ok(HostToolCallOutcome::Failure(message.to_owned()));
        }

        let len = usize::try_from(raw).unwrap_or(0);
        let outcome = match decode_bridge_result(&self.host, &output, len, bridge_status, max_result_bytes, cancel) {
            Ok(outcome) => outcome,
            Err(HostToolCallCancelled) => return Err(HostToolCallCancelled),
        };
        self.host.release_result();
        Ok(outcome)
    }
}

fn decode_bridge_result<H: ToolsHost>(
    host: &H,
    bridge: &[u8],
    len: usize,
    bridge_status: u8,
    max_result_bytes: usize,
    cancel: Option<&CancelToken>,
) -> Result<HostToolCallOutcome, HostToolCallCancelled> {
    if bridge_status == status::RICH || bridge_status == status::RICH_ERROR {
        if len > MAX_RESULT_FRAME_BYTES {
            return Ok(HostToolCallOutcome::Failure(
                "Host image result exceeded its frame limit".to_owned(),
            ));
        }

        let encoded = if len <= bridge.len() {
            bridge[..len].to_vec()
        } else {
            match read_follow_up_result(host, len, cancel) {
                Ok(bytes) => bytes,
                Err(ReadFollowUpError::Cancelled) => return Err(HostToolCallCancelled),
                Err(ReadFollowUpError::TransferFailed) => {
                    return Ok(HostToolCallOutcome::Failure(
                        "Host image result transfer failed".to_owned(),
                    ));
                }
            }
        };
        return match parse_rich_result(
            std::str::from_utf8(&encoded),
            max_result_bytes,
            bridge_status == status::RICH_ERROR,
        ) {
            Ok(outcome) => Ok(outcome),
            Err(outcome) => Ok(outcome),
        };
    }

    if len > bridge.len() || bridge_status > status::FAILURE {
        return Ok(HostToolCallOutcome::Failure(
            "Host tool returned an invalid result".to_owned(),
        ));
    }

    let text = String::from_utf8_lossy(&bridge[..len]).into_owned();
    if bridge_status == status::FAILURE {
        Ok(HostToolCallOutcome::Failure(text))
    } else {
        Ok(HostToolCallOutcome::Success(text))
    }
}

enum ReadFollowUpError {
    Cancelled,
    TransferFailed,
}

fn read_follow_up_result<H: ToolsHost>(
    host: &H,
    len: usize,
    cancel: Option<&CancelToken>,
) -> Result<Vec<u8>, ReadFollowUpError> {
    let mut collected = vec![0u8; len];
    let mut offset = 0usize;
    while offset < len {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(ReadFollowUpError::Cancelled);
        }
        let chunk_cap = (64 * 1024).min(len - offset);
        let count = host.read_result(offset, &mut collected[offset..offset + chunk_cap]);
        if count <= 0 {
            return Err(ReadFollowUpError::TransferFailed);
        }
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        if count > len - offset {
            return Err(ReadFollowUpError::TransferFailed);
        }
        offset += count;
    }
    Ok(collected)
}

fn parse_rich_result(
    encoded: Result<&str, std::str::Utf8Error>,
    max_result_bytes: usize,
    is_error: bool,
) -> Result<HostToolCallOutcome, HostToolCallOutcome> {
    let encoded =
        encoded.map_err(|_| HostToolCallOutcome::Failure("Host tool returned invalid image content".to_owned()))?;
    let parsed: Value = serde_json::from_str(encoded)
        .map_err(|_| HostToolCallOutcome::Failure("Host tool returned invalid image content".to_owned()))?;
    let object = parsed
        .as_object()
        .ok_or_else(|| HostToolCallOutcome::Failure("Host tool returned invalid image content".to_owned()))?;
    let text = object
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| HostToolCallOutcome::Failure("Host image result requires text".to_owned()))?;
    let images_value = object
        .get("images")
        .and_then(Value::as_array)
        .ok_or_else(|| HostToolCallOutcome::Failure("Host image result requires images".to_owned()))?;
    let requested = images_value.len();
    let images = parse_tool_images(images_value);
    let source = if images.len() != requested {
        format!("[Unsupported tool images were omitted.]\n{text}")
    } else {
        text.to_owned()
    };
    let body = cap_host_tool_text(&source, max_result_bytes);
    Ok(HostToolCallOutcome::Rich {
        text: body,
        images,
        is_error,
    })
}

fn cap_host_tool_text(source: &str, max_result_bytes: usize) -> String {
    if source.len() <= max_result_bytes {
        return source.to_owned();
    }
    let mut end = max_result_bytes;
    while end > 0 && !source.is_char_boundary(end) {
        end -= 1;
    }
    source[..end].to_owned()
}

fn parse_tool_images(content: &[Value]) -> Vec<ToolImage> {
    let mut images = Vec::new();
    let mut encoded_bytes = 0usize;
    for item in content {
        if images.len() >= MAX_TOOL_IMAGES {
            break;
        }
        let Some((data, mime_type)) = image_fields(item) else {
            continue;
        };
        let Some(next_bytes) = encoded_bytes.checked_add(data.len()) else {
            break;
        };
        if next_bytes > MAX_RESULT_FRAME_BYTES || !valid_image(data, mime_type) {
            continue;
        }
        images.push(ToolImage {
            data: data.to_owned(),
            mime_type: mime_type.to_owned(),
        });
        encoded_bytes = next_bytes;
    }
    images
}

fn image_fields(item: &Value) -> Option<(&str, &str)> {
    let object = item.as_object()?;
    match object.get("type")?.as_str()? {
        "image" => Some((object.get("data")?.as_str()?, object.get("mimeType")?.as_str()?)),
        "resource" => {
            let resource = object.get("resource")?.as_object()?;
            Some((resource.get("blob")?.as_str()?, resource.get("mimeType")?.as_str()?))
        }
        _ => None,
    }
}

fn valid_image(data: &str, mime_type: &str) -> bool {
    if data.is_empty() || data.len() > MAX_ENCODED_IMAGE_BYTES {
        return false;
    }
    let Ok(bytes) = decode_base64(data) else {
        return false;
    };
    detected_media_type(&bytes) == Some(mime_type)
}

#[cfg(test)]
fn supported_media_type(mime_type: &str) -> bool {
    matches!(mime_type, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
}

fn detected_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, ()> {
    let mut output = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u8;
    for byte in input.bytes().filter(|byte| *byte != b'=') {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(()),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct ScriptHost {
        call: fn(&str, &str, &mut [u8], &mut u8) -> i32,
        reads: Vec<Vec<u8>>,
        released: Cell<bool>,
    }

    impl ToolsHost for ScriptHost {
        fn call_tool(&self, name: &str, arguments_json: &str, output: &mut [u8], status: &mut u8) -> i32 {
            (self.call)(name, arguments_json, output, status)
        }

        fn read_result(&self, offset: usize, output: &mut [u8]) -> i32 {
            let Some(chunk) = self.reads.get(offset / (64 * 1024)) else {
                return -1;
            };
            let count = chunk.len().min(output.len());
            output[..count].copy_from_slice(&chunk[..count]);
            i32::try_from(count).unwrap_or(-1)
        }

        fn release_result(&self) {
            self.released.set(true);
        }
    }

    const PNG: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

    #[test]
    fn js_host_tools_refuses_a_zero_byte_limit_without_calling_the_embedder() {
        let host = ScriptHost {
            call: |_, _, _, _| panic!("should not call"),
            reads: Vec::new(),
            released: Cell::new(false),
        };
        let tools = JsHostTools::new(host);
        assert_eq!(
            tools.call("lookup", "{}", 0, None),
            Ok(HostToolCallOutcome::Failure(
                "Host tool result limit is zero".to_owned()
            ))
        );
    }

    #[test]
    fn js_host_tools_honours_cancellation_before_the_bridge_call() {
        let host = ScriptHost {
            call: |_, _, _, _| panic!("should not call"),
            reads: Vec::new(),
            released: Cell::new(false),
        };
        let token = CancelToken::new();
        token.cancel();
        let tools = JsHostTools::new(host);
        assert_eq!(
            tools.call("lookup", "{}", 1024, Some(&token)),
            Err(HostToolCallCancelled)
        );
    }

    #[test]
    fn js_host_tools_maps_embedder_cancellation_to_a_cancelled_call() {
        let host = ScriptHost {
            call: |_, _, _, _| raw::CANCELLED,
            reads: Vec::new(),
            released: Cell::new(false),
        };
        let token = CancelToken::new();
        let tools = JsHostTools::new(host);
        assert_eq!(
            tools.call("lookup", "{}", 1024, Some(&token)),
            Err(HostToolCallCancelled)
        );
        assert!(token.is_cancelled());
    }

    #[test]
    fn js_host_tools_returns_plain_success_text() {
        let host = ScriptHost {
            call: |_, _, output, bridge_status| {
                *bridge_status = status::SUCCESS;
                output[..2].copy_from_slice(b"ok");
                2
            },
            reads: Vec::new(),
            released: Cell::new(false),
        };
        let tools = JsHostTools::new(host);
        assert_eq!(
            tools.call("lookup", "{}", 1024, None),
            Ok(HostToolCallOutcome::Success("ok".to_owned()))
        );
    }

    #[test]
    fn js_host_tools_returns_plain_failure_text() {
        let host = ScriptHost {
            call: |_, _, output, bridge_status| {
                *bridge_status = status::FAILURE;
                output[..4].copy_from_slice(b"nope");
                4
            },
            reads: Vec::new(),
            released: Cell::new(false),
        };
        let tools = JsHostTools::new(host);
        assert_eq!(
            tools.call("lookup", "{}", 1024, None),
            Ok(HostToolCallOutcome::Failure("nope".to_owned()))
        );
    }

    #[test]
    fn js_host_tools_parses_a_rich_image_result_from_the_bridge() {
        struct BridgeHost {
            payload: Vec<u8>,
            released: Cell<bool>,
        }
        impl ToolsHost for BridgeHost {
            fn call_tool(&self, _: &str, _: &str, output: &mut [u8], status: &mut u8) -> i32 {
                *status = status::RICH;
                output[..self.payload.len()].copy_from_slice(&self.payload);
                i32::try_from(self.payload.len()).expect("length")
            }

            fn read_result(&self, _: usize, _: &mut [u8]) -> i32 {
                -1
            }

            fn release_result(&self) {
                self.released.set(true);
            }
        }
        let payload =
            format!(r#"{{"text":"seen","images":[{{"type":"image","mimeType":"image/png","data":"{PNG}"}}]}}"#);
        let host = BridgeHost {
            payload: payload.into_bytes(),
            released: Cell::new(false),
        };
        let tools = JsHostTools::new(host);
        assert_eq!(
            tools.call("lookup", "{}", 1024, None),
            Ok(HostToolCallOutcome::Rich {
                text: "seen".to_owned(),
                images: vec![ToolImage {
                    data: PNG.to_owned(),
                    mime_type: "image/png".to_owned(),
                }],
                is_error: false,
            })
        );
    }

    #[test]
    fn js_host_tools_reads_overflow_bytes_before_parsing_rich_results() {
        let padding = "x".repeat(BRIDGE_MAX_RESULT_BYTES);
        let payload =
            format!(r#"{{"text":"{padding}","images":[{{"type":"image","mimeType":"image/png","data":"{PNG}"}}]}}"#);
        assert!(payload.len() > BRIDGE_MAX_RESULT_BYTES);
        struct OverflowHost {
            payload: Vec<u8>,
            released: Cell<bool>,
        }
        impl ToolsHost for OverflowHost {
            fn call_tool(&self, _: &str, _: &str, _: &mut [u8], status: &mut u8) -> i32 {
                *status = status::RICH;
                i32::try_from(self.payload.len()).expect("length")
            }

            fn read_result(&self, offset: usize, output: &mut [u8]) -> i32 {
                let rest = &self.payload[offset..];
                let count = rest.len().min(output.len());
                output[..count].copy_from_slice(&rest[..count]);
                i32::try_from(count).expect("count")
            }

            fn release_result(&self) {
                self.released.set(true);
            }
        }
        let host = OverflowHost {
            payload: payload.into_bytes(),
            released: Cell::new(false),
        };
        let total_len = host.payload.len();
        let tools = JsHostTools::new(host);
        assert!(matches!(
            tools.call("lookup", "{}", total_len, None),
            Ok(HostToolCallOutcome::Rich { .. })
        ));
    }

    #[test]
    fn supported_media_type_matches_the_contract_set() {
        assert!(supported_media_type("image/png"));
        assert!(!supported_media_type("image/bmp"));
    }
}
