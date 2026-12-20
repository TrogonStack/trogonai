mod support;

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use support::{MockSandboxBackend, Socket, TerminalFault, TestResult, api_key, call, call_ok, open_socket, read_event};
use tokio_tungstenite::tungstenite::Message;
use trogon_sandbox_contract::{TerminalDimension, TerminalOp};

async fn open_terminal(socket: &mut Socket, lease: &str) -> TestResult<String> {
    let opened = call_ok(
        socket,
        "sandbox_terminal_open",
        json!({"lease_id": lease, "cols": 80, "rows": 24}),
    )
    .await?;
    assert_eq!(opened["outcome"], "opened", "{opened}");
    Ok(opened["terminal_id"].as_str().ok_or("terminal id")?.to_string())
}

#[tokio::test]
async fn open_streams_output_and_forwards_input_resize_and_close() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock.clone(), &api_key("term-1"), "tenant-test").await?;

    let terminal = open_terminal(&mut ws, "lease-term").await?;
    let event = read_event(&mut ws).await?;
    assert_eq!(event["stream_id"], terminal.as_str());
    assert_eq!(event["event"]["type"], "data");
    assert_eq!(mock.terminal_subscriptions(), vec![terminal.clone()]);

    for (tool, payload) in [
        (
            "sandbox_terminal_input",
            json!({"terminal_id": terminal, "data": "bHMK"}),
        ),
        (
            "sandbox_terminal_resize",
            json!({"terminal_id": terminal, "cols": 120, "rows": 40}),
        ),
        ("sandbox_terminal_close", json!({"terminal_id": terminal})),
    ] {
        let result = call_ok(&mut ws, tool, payload).await?;
        assert_eq!(result["outcome"], "done", "{tool}: {result}");
    }

    let ops: Vec<TerminalOp> = mock.terminal_ops().into_iter().map(|(_, _, op)| op).collect();
    assert_eq!(ops.len(), 4);
    assert!(matches!(ops[0], TerminalOp::Open { .. }));
    assert!(matches!(ops[1], TerminalOp::Input { .. }));
    assert_eq!(
        ops[2],
        TerminalOp::Resize {
            cols: TerminalDimension::new(120)?,
            rows: TerminalDimension::new(40)?
        }
    );
    assert_eq!(ops[3], TerminalOp::Close);

    let late = call(
        &mut ws,
        "sandbox_terminal_input",
        json!({"terminal_id": terminal, "data": "eA=="}),
    )
    .await?;
    assert_eq!(late["error"]["code"], "terminal_failed", "{late}");
    assert_eq!(late["error"]["kind"], "not_found", "{late}");
    assert_eq!(mock.terminal_ops().len(), 4);
    Ok(())
}

#[tokio::test]
async fn successful_close_preserves_the_terminal_exit_event() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock.clone(), &api_key("terminal-close-exit"), "tenant-test").await?;
    let terminal = open_terminal(&mut ws, "lease-close-exit").await?;
    read_event(&mut ws).await?;
    support::send(
        &mut ws,
        "close",
        "sandbox_terminal_close",
        json!({"terminal_id":terminal}),
    )
    .await?;
    let result = tokio::time::timeout(Duration::from_secs(1), async {
        let mut replied = false;
        let mut exited = false;
        while !replied || !exited {
            let message = ws.next().await.ok_or("socket closed")??;
            if let Message::Text(text) = message {
                let frame: Value = serde_json::from_str(&text)?;
                match frame["kind"].as_str() {
                    Some("response") if frame["id"] == "close" => {
                        assert!(frame["error"].is_null());
                        assert_eq!(frame["result"]["outcome"], "done");
                        replied = true;
                    }
                    Some("event") if frame["stream_id"] == terminal => {
                        assert_eq!(frame["event"]["type"], "exit");
                        assert_eq!(frame["event"]["exit_code"], 0);
                        exited = true;
                    }
                    _ => {}
                }
            }
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await;
    assert!(result.is_ok(), "successful close discarded the terminal exit event");
    result??;
    let repeat = call_ok(&mut ws, "sandbox_terminal_close", json!({"terminal_id":terminal})).await?;
    assert_eq!(repeat["outcome"], "done");
    assert_eq!(
        mock.terminal_ops()
            .iter()
            .filter(|(_, _, op)| *op == TerminalOp::Close)
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn closing_drains_a_full_outbound_queue_before_timing_out() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    mock.burst_terminal_output_on_close();
    let mut ws = open_socket(mock.clone(), &api_key("terminal-close-burst"), "tenant-test").await?;
    let terminal = open_terminal(&mut ws, "lease-close-burst").await?;
    let greeting = read_event(&mut ws).await?;
    assert_eq!(greeting["event"]["seq"], 0);
    let capacity = mock.terminal_queue_capacity(&terminal).ok_or("terminal queue")?;
    support::send(
        &mut ws,
        "burst-close",
        "sandbox_terminal_close",
        json!({"terminal_id":terminal}),
    )
    .await?;
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        let mut response_seen = false;
        let mut exit_seen = false;
        let mut next_sequence = 1;
        while !response_seen || !exit_seen {
            let message = ws.next().await.ok_or("socket closed")??;
            if let Message::Text(text) = message {
                let frame: Value = serde_json::from_str(&text)?;
                match frame["kind"].as_str() {
                    Some("response") if frame["id"] == "burst-close" => {
                        assert!(
                            frame["error"].is_null(),
                            "close rejected while its own output queue was readable"
                        );
                        assert_eq!(frame["result"]["outcome"], "done");
                        response_seen = true;
                    }
                    Some("event") if frame["stream_id"] == terminal => {
                        assert_eq!(frame["event"]["seq"], next_sequence);
                        next_sequence += 1;
                        match frame["event"]["type"].as_str() {
                            Some("data") => assert_eq!(frame["event"]["data"], "eA=="),
                            Some("exit") => {
                                assert_eq!(frame["event"]["exit_code"], 0);
                                exit_seen = true;
                            }
                            _ => return Err("unexpected terminal event".into()),
                        }
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(next_sequence, capacity + 2);
        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await;
    assert!(result.is_ok(), "terminal close starved its own full outbound queue");
    result??;
    assert_eq!(
        mock.terminal_ops()
            .iter()
            .filter(|(_, _, op)| *op == TerminalOp::Close)
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn a_close_timeout_preserves_completion_for_retry_without_closing_twice() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    mock.hold_terminal_exit();
    let mut ws = open_socket(mock.clone(), &api_key("terminal-close-timeout"), "tenant-test").await?;
    let terminal = open_terminal(&mut ws, "lease-close-timeout").await?;
    read_event(&mut ws).await?;
    let timeout = call(&mut ws, "sandbox_terminal_close", json!({"terminal_id":terminal})).await?;
    assert_eq!(timeout["error"]["code"], "terminal_output_incomplete");
    assert_eq!(timeout["error"]["kind"], "timeout");
    assert_eq!(timeout["error"]["retryable"], true);
    assert_eq!(timeout["error"]["outcome_unknown"], true);
    let input = call(
        &mut ws,
        "sandbox_terminal_input",
        json!({"terminal_id":terminal,"data":"eA=="}),
    )
    .await?;
    assert_eq!(input["error"]["kind"], "not_found");
    assert!(mock.release_terminal_exit(&terminal));
    let exit = read_event(&mut ws).await?;
    assert_eq!(exit["event"]["type"], "exit");
    let retry = call_ok(&mut ws, "sandbox_terminal_close", json!({"terminal_id":terminal})).await?;
    assert_eq!(retry["outcome"], "done");
    assert_eq!(
        mock.terminal_ops()
            .iter()
            .filter(|(_, _, op)| *op == TerminalOp::Close)
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn a_socket_cannot_drive_or_close_another_sockets_terminal() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let key = api_key("term-2");
    let addr = support::serve(support::test_state(&key, "tenant-test", mock.clone()).await?).await?;
    let mut owner = support::connect_with_token(addr, &support::session_token(addr, &key).await?).await?;
    let mut intruder = support::connect_with_token(addr, &support::session_token(addr, &key).await?).await?;

    let terminal = open_terminal(&mut owner, "lease-owner").await?;
    for (tool, payload) in [
        (
            "sandbox_terminal_input",
            json!({"terminal_id": terminal, "data": "eA=="}),
        ),
        (
            "sandbox_terminal_resize",
            json!({"terminal_id": terminal, "cols": 10, "rows": 10}),
        ),
    ] {
        let response = call(&mut intruder, tool, payload).await?;
        assert_eq!(response["error"]["kind"], "not_found", "{tool}: {response}");
    }
    let close = call_ok(
        &mut intruder,
        "sandbox_terminal_close",
        json!({"terminal_id": terminal}),
    )
    .await?;
    assert_eq!(close["outcome"], "done");
    assert_eq!(mock.terminal_ops().len(), 1);
    let still = call_ok(
        &mut owner,
        "sandbox_terminal_input",
        json!({"terminal_id": terminal, "data": "eA=="}),
    )
    .await?;
    assert_eq!(still["outcome"], "done");
    Ok(())
}

#[tokio::test]
async fn open_on_a_provider_without_pty_is_a_typed_unsupported_error() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    mock.set_terminal_unsupported(true);
    let mut ws = open_socket(mock, &api_key("term-3"), "tenant-test").await?;
    let response = call(
        &mut ws,
        "sandbox_terminal_open",
        json!({"lease_id": "lease-x", "cols": 80, "rows": 24}),
    )
    .await?;
    assert_eq!(response["error"]["code"], "unsupported", "{response}");
    assert_eq!(response["error"]["retryable"], false);
    Ok(())
}

#[tokio::test]
async fn bad_dimensions_and_ids_are_refused_before_the_backend() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock.clone(), &api_key("term-4"), "tenant-test").await?;
    for payload in [
        json!({"lease_id": "lease-x", "cols": 0, "rows": 24}),
        json!({"lease_id": "lease-x", "cols": 80}),
    ] {
        let response = call(&mut ws, "sandbox_terminal_open", payload).await?;
        assert_eq!(response["error"]["code"], "invalid_payload", "{response}");
    }
    let empty_id = call(&mut ws, "sandbox_terminal_close", json!({"terminal_id": ""})).await?;
    assert_eq!(empty_id["error"]["code"], "invalid_payload");
    assert!(mock.terminal_ops().is_empty());
    assert!(mock.terminal_subscriptions().is_empty());
    Ok(())
}

#[tokio::test]
async fn disconnect_skips_persistent_shells_including_natural_exits() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut socket = open_socket(mock.clone(), &api_key("term-drop"), "tenant-test").await?;
    for exited in [false, true] {
        let opened = call_ok(
            &mut socket,
            "sandbox_terminal_open",
            json!({"lease_id":"lease-drop","cols":80,"rows":24,"persistent":true}),
        )
        .await?;
        let id = opened["terminal_id"].as_str().ok_or("missing id")?;
        assert_eq!(read_event(&mut socket).await?["stream_id"], id);
        if exited {
            let _ = mock.release_terminal_exit(id);
            assert_eq!(read_event(&mut socket).await?["event"]["type"], "exit");
        }
    }
    let ordinary = open_terminal(&mut socket, "lease-drop").await?;
    let _ = read_event(&mut socket).await?;
    drop(socket);
    tokio::time::timeout(support::WAIT, async {
        while !mock.terminal_ops().iter().any(|(_, _, op)| *op == TerminalOp::Close) {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let closed: Vec<_> = mock
        .terminal_ops()
        .into_iter()
        .filter(|(_, _, op)| *op == TerminalOp::Close)
        .map(|(_, id, _)| id.as_str().to_owned())
        .collect();
    assert_eq!(closed, [ordinary]);
    Ok(())
}

#[tokio::test]
async fn dropping_the_socket_closes_its_open_terminals() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock.clone(), &api_key("term-5"), "tenant-test").await?;
    let terminal = open_terminal(&mut ws, "lease-drop").await?;
    drop(ws);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let closed = mock
                .terminal_ops()
                .iter()
                .any(|(_, id, op)| id.as_str() == terminal && *op == TerminalOp::Close);
            if closed {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn open_failures_map_to_typed_errors_and_clean_up() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock.clone(), &api_key("term-6"), "tenant-test").await?;
    let open = json!({"lease_id": "lease-x", "cols": 80, "rows": 24, "cmd": ["sh"], "env": {"A": "b"}, "cwd": "/tmp"});

    mock.set_terminal_fault(Some(TerminalFault::Failed));
    let failed = call(&mut ws, "sandbox_terminal_open", open.clone()).await?;
    assert_eq!(failed["error"]["code"], "terminal_failed", "{failed}");

    mock.set_terminal_fault(Some(TerminalFault::Denied));
    let denied = call(&mut ws, "sandbox_terminal_open", open.clone()).await?;
    assert_eq!(denied["error"]["code"], "lease_denied", "{denied}");

    mock.set_terminal_fault(Some(TerminalFault::Timeout));
    let before = mock.terminal_ops().len();
    let timeout = call(&mut ws, "sandbox_terminal_open", open.clone()).await?;
    assert!(timeout["error"].is_object(), "{timeout}");
    assert_eq!(mock.terminal_ops().len(), before + 2, "the open and a cleanup close");

    mock.set_terminal_fault(None);
    mock.fail_terminal_subscription("no subscription");
    let subscribe = call(&mut ws, "sandbox_terminal_open", open).await?;
    assert_eq!(subscribe["error"]["code"], "backend", "{subscribe}");
    Ok(())
}

#[tokio::test]
async fn a_socket_holds_a_bounded_number_of_terminals() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock, &api_key("term-7"), "tenant-test").await?;
    let mut last: Value = Value::Null;
    for _ in 0..33 {
        last = call(
            &mut ws,
            "sandbox_terminal_open",
            json!({"lease_id": "lease-many", "cols": 80, "rows": 24}),
        )
        .await?;
    }
    assert_eq!(last["error"]["code"], "terminal_failed", "{last}");
    assert_eq!(last["error"]["kind"], "too_many_terminals", "{last}");
    Ok(())
}

#[tokio::test]
async fn close_response_follows_the_terminal_exit_on_the_socket() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock, &api_key("terminal-close-order"), "tenant-test").await?;
    {
        let terminal = open_terminal(&mut ws, "lease-close-order").await?;
        read_event(&mut ws).await?;
        support::send(
            &mut ws,
            "ordered-close",
            "sandbox_terminal_close",
            json!({"terminal_id":terminal}),
        )
        .await?;
        tokio::time::timeout(Duration::from_secs(1), async {
            let mut exit_seen = false;
            loop {
                let message = ws.next().await.ok_or("socket closed")??;
                if let Message::Text(text) = message {
                    let frame: Value = serde_json::from_str(&text)?;
                    if frame["kind"] == "event" && frame["stream_id"] == terminal {
                        assert_eq!(frame["event"]["type"], "exit");
                        exit_seen = true;
                    } else if frame["kind"] == "response" && frame["id"] == "ordered-close" {
                        assert!(frame["error"].is_null(), "{frame}");
                        assert!(exit_seen, "close response preceded its queued terminal exit");
                        return Ok::<(), Box<dyn std::error::Error>>(());
                    }
                }
            }
        })
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn a_failed_backend_close_preserves_output_for_a_successful_retry() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock.clone(), &api_key("terminal-close-retry"), "tenant-test").await?;
    let terminal = open_terminal(&mut ws, "lease-close-retry").await?;
    read_event(&mut ws).await?;
    mock.set_terminal_fault(Some(TerminalFault::Timeout));
    let failed = call(&mut ws, "sandbox_terminal_close", json!({"terminal_id":terminal})).await?;
    assert_eq!(failed["error"]["code"], "timeout", "{failed}");
    mock.set_terminal_fault(None);
    let retry = call_ok(&mut ws, "sandbox_terminal_close", json!({"terminal_id":terminal})).await?;
    assert_eq!(retry["outcome"], "done");
    assert_eq!(
        mock.terminal_ops()
            .iter()
            .filter(|(_, _, op)| *op == TerminalOp::Close)
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn a_stopped_forwarder_advises_connection_cleanup_instead_of_close_retry() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let mut ws = open_socket(mock.clone(), &api_key("terminal-forwarder-stop"), "tenant-test").await?;
    let terminal = open_terminal(&mut ws, "lease-forwarder-stop").await?;
    read_event(&mut ws).await?;
    assert!(mock.stop_terminal_output(&terminal));
    let failed = call(&mut ws, "sandbox_terminal_close", json!({"terminal_id":terminal})).await?;
    assert_eq!(failed["error"]["kind"], "forwarder_stopped");
    assert_eq!(failed["error"]["retryable"], false);
    assert_eq!(
        failed["error"]["hint"],
        "close this connection; terminal output forwarding has stopped"
    );
    Ok(())
}

#[tokio::test]
async fn cloned_gateway_replays_across_listeners_but_isolates_distinct_gateways() -> TestResult {
    use support::{connect_with_token, serve_router, session_token, test_state};
    use trogon_sandbox_ws_gateway::TerminalGateway;

    let mock = Arc::new(MockSandboxBackend::new());
    let key = api_key("handoff");
    let state = test_state(&key, "tenant-test", mock.clone()).await?;
    let gateway = TerminalGateway::new(state.clone());
    let first = serve_router(gateway.router(vec![])).await?;
    let second = serve_router(gateway.clone().router(vec![])).await?;
    let separate = serve_router(TerminalGateway::new(state).router(vec![])).await?;
    let token = session_token(first, &key).await?;
    let mut owner = connect_with_token(first, &token).await?;
    let opened = call_ok(
        &mut owner,
        "sandbox_terminal_open",
        json!({"lease_id":"lease-test","cols":80,"rows":24,"persistent":true}),
    )
    .await?;
    let handle = json!({"terminal_id":opened["terminal_id"]});
    let attach = json!({"lease_id":"lease-test","terminal_id":opened["terminal_id"]});
    assert_eq!(read_event(&mut owner).await?["event"]["seq"], 0);
    call_ok(&mut owner, "sandbox_terminal_detach", handle.clone()).await?;
    drop(owner);
    let mut outsider = connect_with_token(separate, &token).await?;
    support::call_err(&mut outsider, "sandbox_terminal_attach", attach.clone()).await?;
    let mut resumed = connect_with_token(second, &token).await?;
    call_ok(&mut resumed, "sandbox_terminal_attach", attach).await?;
    assert_eq!(read_event(&mut resumed).await?["event"]["seq"], 0);
    call_ok(&mut resumed, "sandbox_terminal_close", handle).await?;
    assert_eq!(mock.terminal_subscriptions().len(), 1);
    Ok(())
}
