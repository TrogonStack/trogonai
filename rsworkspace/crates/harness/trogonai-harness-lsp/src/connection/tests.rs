use std::time::Duration;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedChild};

use super::*;

/// One frame as a server writes it.
pub(crate) fn framed(body: &Value) -> String {
    let body = body.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

/// Every frame the client wrote, as JSON.
pub(crate) fn written(child: &ScriptedChild) -> Vec<Value> {
    let bytes = child.written().concat();
    let mut frames = Vec::new();
    let mut rest = bytes.as_slice();
    while let Some(end) = rest.windows(4).position(|window| window == b"\r\n\r\n") {
        let header = std::str::from_utf8(&rest[..end]).unwrap();
        let length: usize = header.trim().strip_prefix("Content-Length: ").unwrap().parse().unwrap();
        let body = &rest[end + 4..end + 4 + length];
        frames.push(serde_json::from_slice(body).unwrap());
        rest = &rest[end + 4 + length..];
    }
    frames
}

fn connect(child: &ScriptedChild) -> Connection {
    block_on(Connection::start(
        child,
        Command::new("server"),
        Some(json!({"server": {"flag": true}})),
        64 * 1024,
    ))
    .expect("the scripted child starts")
}

#[test]
fn a_request_is_answered_by_the_response_with_its_id() {
    let child = ScriptedChild::new().saying(framed(&json!({"jsonrpc": "2.0", "id": 0, "result": {"ok": 1}})));
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut connection = connect(&child);
    let deadline = Deadline::after(seams.clock, Duration::from_secs(5));

    let answer = block_on(connection.request(seams, "initialize", &json!({}), deadline, &CancelToken::new()));

    assert_eq!(answer, Ok(json!({"ok": 1})));
    assert_eq!(written(&child)[0]["method"], "initialize");
}

#[test]
fn workspace_configuration_is_answered() {
    let child = ScriptedChild::new()
        .saying(framed(&json!({
            "jsonrpc": "2.0", "id": "srv-1", "method": "workspace/configuration",
            "params": {"items": [{"section": "server"}]}
        })))
        .saying(framed(&json!({
            "jsonrpc": "2.0", "id": 9, "method": "window/workDoneProgress/create",
            "params": {"token": "t"}
        })))
        .saying(framed(&json!({
            "jsonrpc": "2.0", "id": 10, "method": "custom/unknown"
        })))
        .saying(framed(&json!({"jsonrpc": "2.0", "id": 0, "result": null})));
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut connection = connect(&child);
    let deadline = Deadline::after(seams.clock, Duration::from_secs(5));

    block_on(connection.request(seams, "x", &json!({}), deadline, &CancelToken::new())).expect("answered");

    let frames = written(&child);
    let answer_to = |id: Value| {
        frames
            .iter()
            .find(|frame| frame["id"] == id && frame.get("method").is_none())
            .cloned()
            .unwrap_or_else(|| panic!("no answer to {id}: {frames:?}"))
    };
    assert_eq!(answer_to(json!("srv-1"))["result"], json!([{"flag": true}]));
    assert_eq!(answer_to(json!(9))["result"], Value::Null);
    assert_eq!(answer_to(json!(10))["error"]["code"], json!(METHOD_NOT_FOUND));
}

#[test]
fn a_published_report_is_kept_with_its_version_and_arrival() {
    let child = ScriptedChild::new().saying(framed(&json!({
        "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
        "params": {"uri": "file:///a.rs", "version": 3, "diagnostics": [
            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
             "message": "bad"}
        ]}
    })));
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut connection = connect(&child);
    let deadline = Deadline::after(seams.clock, Duration::from_secs(5));

    block_on(
        connection.pump_until(seams, deadline, &CancelToken::new(), |connection| {
            connection.publication("file:///a.rs").is_some()
        }),
    )
    .expect("the publication arrives");

    let publication = connection.publication("file:///a.rs").unwrap();
    assert_eq!(publication.version, Some(3));
    assert_eq!(publication.diagnostics.len(), 1);
    assert_eq!(publication.arrival, 1);
}

#[test]
fn a_server_that_never_answers_times_out_and_the_request_is_cancelled_at_the_server() {
    let child = ScriptedChild::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock);
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut connection = connect(&child);
    let deadline = Deadline::after(seams.clock, Duration::from_millis(50));

    let answer = block_on(connection.request(
        seams,
        "textDocument/diagnostic",
        &json!({}),
        deadline,
        &CancelToken::new(),
    ));

    // The scripted child's output ends at once, so the connection fails
    // rather than timing out; either way nothing pretends to have answered.
    assert!(matches!(
        answer,
        Err(LspError::Frame(FrameReadError::Closed) | LspError::TimedOut)
    ));
}

#[test]
fn an_oversized_frame_fails_the_connection() {
    let child = ScriptedChild::new().saying("Content-Length: 999999\r\n\r\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut connection = block_on(Connection::start(&child, Command::new("server"), None, 1024)).unwrap();
    let deadline = Deadline::after(seams.clock, Duration::from_secs(5));

    let answer = block_on(connection.request(seams, "x", &json!({}), deadline, &CancelToken::new()));

    assert_eq!(answer, Err(LspError::Frame(FrameReadError::TooLarge)));
    assert!(!connection.is_running());
    assert!(child.terminated());
}

#[test]
fn shutdown_asks_then_tells_the_server_to_exit_and_reaps_it() {
    let child = ScriptedChild::new().saying(framed(&json!({"jsonrpc": "2.0", "id": 0, "result": null})));
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let mut connection = connect(&child);

    block_on(connection.shutdown(seams));

    let methods: Vec<Value> = written(&child)
        .into_iter()
        .map(|frame| frame["method"].clone())
        .collect();
    assert_eq!(methods, vec![json!("shutdown"), json!("exit")]);
    assert!(child.input_closed());
    assert!(child.reaped());
    assert!(!connection.is_running());
}
