use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use super::*;

pub(super) fn exchange(listener: &TcpListener, path: &str, media: &str, answer: &str) -> Value {
    exchange_with_status(listener, path, media, 200, answer)
}

fn exchange_with_status(listener: &TcpListener, path: &str, media: &str, status: u16, answer: &str) -> Value {
    let deadline = Instant::now() + FRAME_WAIT;
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("expected a request: {error}"),
        }
    };
    stream.set_nonblocking(false).expect("blocking socket");
    stream.set_read_timeout(Some(FRAME_WAIT)).expect("read deadline");
    let mut reader = BufReader::new(&stream);
    let mut lines = reader.by_ref().lines();
    assert_eq!(
        lines.next().expect("request").expect("line"),
        format!("POST /v1/{path} HTTP/1.1")
    );
    let mut length = None;
    let mut accepted = false;
    for line in lines {
        let line = line.expect("header");
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').expect("header field");
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse::<usize>().expect("length"));
        }
        if name.eq_ignore_ascii_case("accept") && value.trim() == media {
            accepted = true;
        }
    }
    assert!(accepted, "client accepts {media}");
    let mut body = vec![0; length.expect("content length")];
    reader.read_exact(&mut body).expect("complete request");
    write!(
        stream,
        "HTTP/1.1 {status} Fixture\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    )
    .expect("write reply");
    serde_json::from_slice(&body).expect("JSON request")
}

pub(super) fn fixture(replies: Vec<Value>) -> (Command, tempfile::TempDir, thread::JoinHandle<Vec<Value>>) {
    fixture_with_status(200, replies)
}

fn fixture_with_status(
    status: u16,
    replies: Vec<Value>,
) -> (Command, tempfile::TempDir, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("local Responses proxy");
    listener.set_nonblocking(true).expect("bounded accepts");
    let url = format!("http://{}/v1", listener.local_addr().expect("proxy address"));
    let home = tempfile::tempdir().expect("home");
    let mut command = launch(&url, home.path());
    command.env("TROGONAI_HOSTED_PROVIDER",json!({"localproxy":{
        "protocol":"openai-responses","base_url":url,
        "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
        "model_metadata":{"responses-model":{"context_window":128000,"max_output_tokens":4096,"supports_tool_use":true}}
    }}).to_string());
    let server = thread::spawn(move || {
        replies
            .into_iter()
            .map(|reply| {
                let request =
                    exchange_with_status(&listener, "responses", "application/json", status, &reply.to_string());
                assert_eq!(request["stream"], false);
                request
            })
            .collect()
    });
    (command, home, server)
}

fn lookup() -> Value {
    json!({"id":"fc_lookup","type":"function_call","name":"lookup","call_id":"call_lookup","arguments":"{\"to\":\"name\"}"})
}

fn json_session(client: &mut AcpClient) -> String {
    let mut init = initialize(&["lookup"], 2);
    let options = &mut init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"];
    options["jsonResponses"] = json!(true);
    options["callUsage"] = json!(true);
    session(client, init)
}

#[test]
fn json_responses_send_one_tool_and_replay_its_result_without_storage() {
    let (command, _home, server) = fixture(vec![
        json!({"id":"resp_first","status":"completed","store":false,
            "usage":{"input_tokens":24,"output_tokens":6,"total_tokens":30},
            "output":[
            {"type":"message","id":"msg_lead","role":"assistant","content":[{"type":"output_text","text":"Checking now."}]},
            lookup()
        ]}),
        json!({"id":"resp_answer","status":"completed",
            "usage":{"input_tokens":53,"output_tokens":8,"total_tokens":61,
                "input_tokens_details":{"cached_tokens":17},"output_tokens_details":{"reasoning_tokens":2}},
            "output":[
            {"type":"message","id":"msg_answer","role":"assistant","content":[{"type":"output_text","text":"The result is ready."}]}
        ]}),
    ]);
    let mut client = AcpClient::start(command);
    let id = json_session(&mut client);
    let mut dispatched = 0;
    let response = run(&mut client, &id, |method, params| match method {
        "session/request_permission" => allow(params),
        "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "_libtrogonai/tool_call" => {
            dispatched += 1;
            assert_eq!(params["input"], json!({"to":"name"}));
            json!({"toolCallId":params["toolCallId"],"content":"ready"})
        }
        _ => panic!("unexpected method {method}"),
    });
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(dispatched, 1);
    let calls = response["result"]["_meta"]["libtrogonai"]["hosted"]["calls"]
        .as_array()
        .expect("one receipt per response");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["usage"]["input_tokens"], 24);
    assert!(calls[0]["usage"]["cache_read_tokens"].is_null());
    assert!(calls[0]["usage"]["reasoning_tokens"].is_null());
    assert_eq!(calls[1]["usage"]["input_tokens"], 53);
    assert_eq!(calls[1]["usage"]["cache_read_tokens"], 17);
    assert_eq!(calls[1]["usage"]["output_tokens"], 8);
    assert_eq!(calls[1]["usage"]["reasoning_tokens"], 2);
    let requests = server.join().expect("served two calls");
    assert_eq!(requests[1]["input"].to_string().matches("Checking now.").count(), 1);
    for request in &requests {
        assert_eq!(request["store"], false);
        assert!(request.get("previous_response_id").is_none());
    }
    assert!(
        requests[1]["input"]
            .as_array()
            .expect("input")
            .iter()
            .any(|item| item["type"] == "function_call_output"
                && item["call_id"] == "call_lookup"
                && item["output"] == "ready")
    );
}

#[test]
fn partial_refused_or_malformed_json_responses_never_ask_for_permission() {
    let refusal = json!({"type":"message","role":"assistant","id":"msg_refusal","content":[{"type":"refusal","refusal":"declined"}]});
    for (reply, stop) in [
        (
            json!({"id":"resp_cut","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[lookup()]}),
            Some("max_tokens"),
        ),
        (
            json!({"id":"resp_refused","status":"completed","output":[lookup(),refusal]}),
            Some("refusal"),
        ),
        (
            json!({"id":"resp_bad","status":"completed","output":[lookup(),lookup()]}),
            None,
        ),
        (
            json!({"id":"resp_bad","status":"completed","output":[lookup(),{"type":"function_call","id":"fc_invalid","call_id":"call_bad","name":"lookup","arguments":"{"}]}),
            None,
        ),
        (
            json!({"id":"resp_failed","status":"failed","output":[lookup()],"error":{"code":"server_error","message":"private detail"}}),
            None,
        ),
    ] {
        let (command, _home, server) = fixture(vec![reply]);
        let mut client = AcpClient::start(command);
        let id = json_session(&mut client);
        let response = run(&mut client, &id, |method, _| {
            assert_eq!(method, "_libtrogonai/before_model_call");
            json!({"messages":[]})
        });
        if let Some(reason) = stop {
            assert_eq!(response["result"]["stopReason"], reason, "{response}");
        } else {
            assert!(response.get("error").is_some(), "{response}");
        }
        assert_eq!(server.join().expect("only the initial call").len(), 1);
    }
}

fn expect_failure(version: u8, status: u16, reply: Value, expected: &str) {
    let (command, _home, server) = fixture_with_status(status, vec![reply]);
    let mut client = AcpClient::start(command);
    let mut init = initialize(&["lookup"], 2);
    init["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"]["jsonResponses"] = json!(true);
    if version == 2 {
        init =
            json!({"protocolVersion":2,"info":{"name":"host","version":"1"},"capabilities":init["clientCapabilities"]});
    }
    let id = session(&mut client, init);
    let request = client.begin_prompt(&id, "Test");
    let deadline = Instant::now() + FRAME_WAIT;
    let mut approved = false;
    loop {
        let frame = client
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("terminal error");
        assert!(!frame.to_string().contains("private detail"));
        if frame.get("method").is_none() {
            assert_eq!(frame["id"], request);
            if version == 1 {
                assert_eq!(frame["error"]["data"]["code"], expected, "{frame}");
                break;
            }
            assert!(frame["result"]["messageId"].is_string(), "{frame}");
        } else if frame["method"] == "session/update" {
            let update = &frame["params"]["update"];
            if update["state"] == "idle" {
                assert_eq!(version, 2);
                assert_eq!(update["stopReason"], "error");
                assert_eq!(update["error"]["data"]["code"], expected, "{frame}");
                break;
            }
        } else {
            assert_eq!(frame["method"], "_libtrogonai/before_model_call");
            assert!(!approved, "a refusal cannot authorize a retry");
            approved = true;
            client.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":{"messages":[]}}));
        }
    }
    assert!(approved);
    assert_eq!(server.join().expect("one request").len(), 1);
}

#[test]
fn hosted_recovery_distinguishes_context_and_quota_from_ordinary_http_refusals() {
    for (version, status, code, expected) in [
        (1, 400, "context_length_exceeded", "CONTEXT_CAPACITY_EXCEEDED"),
        (2, 422, "context_length_exceeded", "CONTEXT_CAPACITY_EXCEEDED"),
        (1, 400, "invalid_value", "PROVIDER_INVALID_REQUEST"),
        (2, 429, "insufficient_quota", "PROVIDER_QUOTA_EXHAUSTED"),
        (1, 429, "rate_limit_exceeded", "PROVIDER_RATE_LIMITED"),
        (1, 408, "request_timeout", "PROVIDER_TIMEOUT"),
        (2, 504, "gateway_timeout", "PROVIDER_TIMEOUT"),
    ] {
        let reply =
            json!({"error":{"code":code,"message":"private detail context_length_exceeded insufficient_quota"}});
        expect_failure(version, status, reply, expected);
    }
}

#[test]
fn hosted_recovery_keeps_reported_json_failures_distinct_from_uncertain_results() {
    for (version, code, expected) in [
        (1, "context_length_exceeded", "CONTEXT_CAPACITY_EXCEEDED"),
        (2, "insufficient_quota", "PROVIDER_QUOTA_EXHAUSTED"),
        (1, "server_error", "PROVIDER_ERROR"),
        (2, "rate_limit_exceeded", "PROVIDER_RATE_LIMITED"),
        (1, "", "PROVIDER_OUTCOME_UNKNOWN"),
    ] {
        let reply = json!({"id":"resp_failed","status":"failed","output":[lookup()],"error":{"code":code,"message":"private detail"}});
        expect_failure(version, 200, reply, expected);
    }
}
