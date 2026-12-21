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

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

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
        Err(HostToolCallCancelledError)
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
        Err(HostToolCallCancelledError)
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
    let payload = format!(r#"{{"text":"seen","images":[{{"type":"image","mimeType":"image/png","data":"{PNG}"}}]}}"#);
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
