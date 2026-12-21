mod support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::SystemTime;

use serde_json::{Value, json};
use support::{
    MockSandboxBackend, Socket, TestResult, WAIT, api_key, call_err, call_ok, connect_with_token, read_event, serve,
    session_token, test_state,
};
use trogon_sandbox_auth::{ApiKeyRecord, BearerToken, InMemoryApiKeyStore};
use trogon_sandbox_contract::{ServiceAccountId, TenantId, TerminalOp};

async fn gateway(mock: Arc<MockSandboxBackend>) -> TestResult<SocketAddr> {
    serve(authority(mock).await?).await
}

async fn authority(mock: Arc<MockSandboxBackend>) -> TestResult<trogon_sandbox_ws_gateway::AppState> {
    let mut state = test_state(&api_key("owner"), "tenant-test", mock).await?;
    let keys = Arc::new(InMemoryApiKeyStore::new());
    for (label, tenant, account) in [
        ("owner", "tenant-test", "service-account"),
        ("peer", "tenant-test", "other-account"),
        ("outsider", "other-tenant", "service-account"),
    ] {
        let record = ApiKeyRecord::new(
            TenantId::new(tenant)?,
            ServiceAccountId::new(account),
            label,
            SystemTime::now(),
        );
        keys.insert(BearerToken::new(api_key(label))?.hash(), record).await;
    }
    state.api_keys = keys;
    Ok(state)
}

async fn connect(addr: SocketAddr, label: &str) -> TestResult<Socket> {
    connect_with_token(addr, &session_token(addr, &api_key(label)).await?).await
}

async fn open(socket: &mut Socket) -> TestResult<String> {
    let result = call_ok(
        socket,
        "sandbox_terminal_open",
        json!({"lease_id":"lease-test","cols":80,"rows":24,"persistent":true}),
    )
    .await?;
    assert_eq!(result["outcome"], "opened");
    assert_eq!(result["persistent"], true);
    let id = result["terminal_id"].as_str().ok_or("missing terminal id")?;
    assert_eq!(event(socket, id).await?["seq"], 0);
    Ok(id.to_owned())
}

async fn event(socket: &mut Socket, id: &str) -> TestResult<Value> {
    let frame = read_event(socket).await?;
    assert_eq!(frame["stream_id"], id);
    Ok(frame["event"].clone())
}

async fn attach(socket: &mut Socket, id: &str, read_only: bool) -> TestResult {
    let result = call_ok(
        socket,
        "sandbox_terminal_attach",
        json!({"lease_id":"lease-test","terminal_id":id,"resume_from":0,"read_only":read_only}),
    )
    .await?;
    assert_eq!(result["outcome"], "opened");
    assert_eq!(result["terminal_id"], id);
    assert_eq!(result["persistent"], true);
    if read_only {
        assert_eq!(result["read_only"], true);
    }
    Ok(())
}

#[tokio::test]
async fn disconnect_closes_only_the_default_shell_and_another_device_resumes_the_same_stream() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let addr = gateway(mock.clone()).await?;
    let mut first = connect(addr, "owner").await?;
    let id = open(&mut first).await?;
    let ephemeral = call_ok(
        &mut first,
        "sandbox_terminal_open",
        json!({"lease_id":"lease-test","cols":80,"rows":24}),
    )
    .await?;
    let transient = ephemeral["terminal_id"].as_str().ok_or("missing terminal id")?;
    assert_eq!(event(&mut first, transient).await?["seq"], 0);
    drop(first);
    tokio::time::timeout(WAIT, async {
        while !mock
            .terminal_ops()
            .iter()
            .any(|(_, terminal, op)| terminal.as_str() == transient && *op == TerminalOp::Close)
        {
            tokio::task::yield_now().await;
        }
    })
    .await?;

    assert!(mock.emit_terminal_data(&id));
    let mut second = connect(addr, "owner").await?;
    attach(&mut second, &id, false).await?;
    assert_eq!(
        event(&mut second, &id).await?,
        json!({"type":"data","seq":1,"data":"eA=="})
    );
    call_ok(
        &mut second,
        "sandbox_terminal_input",
        json!({"terminal_id":id,"data":"eA=="}),
    )
    .await?;
    assert!(mock.emit_terminal_data(&id));
    assert_eq!(event(&mut second, &id).await?["seq"], 2);
    let close = call_ok(&mut second, "sandbox_terminal_close", json!({"terminal_id":id})).await?;
    assert_eq!(close["outcome"], "done");
    call_err(
        &mut second,
        "sandbox_terminal_attach",
        json!({"lease_id":"lease-test","terminal_id":id}),
    )
    .await?;
    assert_eq!(mock.terminal_subscriptions(), [id.clone(), transient.to_owned()]);
    let ops: Vec<_> = mock
        .terminal_ops()
        .into_iter()
        .filter(|(_, terminal, _)| terminal.as_str() == id)
        .map(|(_, _, op)| op)
        .collect();
    assert!(matches!(
        &ops[..],
        [TerminalOp::Open { .. }, TerminalOp::Input { .. }, TerminalOp::Close]
    ));
    Ok(())
}

#[tokio::test]
async fn knowing_the_id_does_not_grant_output_across_accounts_tenants_or_leases() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let addr = gateway(mock.clone()).await?;
    let mut owner = connect(addr, "owner").await?;
    let id = open(&mut owner).await?;
    call_ok(&mut owner, "sandbox_terminal_detach", json!({"terminal_id":id})).await?;
    for (label, lease) in [
        ("peer", "lease-test"),
        ("outsider", "lease-test"),
        ("owner", "lease-other"),
    ] {
        let mut socket = connect(addr, label).await?;
        for read_only in [false, true] {
            call_err(
                &mut socket,
                "sandbox_terminal_attach",
                json!({"terminal_id":id,"lease_id":lease,"read_only":read_only}),
            )
            .await?;
        }
    }
    let mut authorized = connect(addr, "owner").await?;
    attach(&mut authorized, &id, false).await?;
    assert_eq!(mock.terminal_ops().len(), 1);
    assert_eq!(mock.terminal_subscriptions(), std::slice::from_ref(&id));
    call_ok(&mut authorized, "sandbox_terminal_close", json!({"terminal_id":id})).await?;
    Ok(())
}

#[tokio::test]
async fn readers_cannot_control_the_shell_and_only_one_socket_can_write_until_detach() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let addr = gateway(mock.clone()).await?;
    let mut writer = connect(addr, "owner").await?;
    let mut reader = connect(addr, "owner").await?;
    let mut next = connect(addr, "owner").await?;
    let id = open(&mut writer).await?;
    let input = json!({"terminal_id":id,"data":"eA=="});
    let handle = json!({"terminal_id":id});
    call_err(
        &mut next,
        "sandbox_terminal_attach",
        json!({"lease_id":"lease-test","terminal_id":id}),
    )
    .await?;
    attach(&mut reader, &id, true).await?;
    for (tool, payload) in [
        ("sandbox_terminal_input", input.clone()),
        (
            "sandbox_terminal_resize",
            json!({"terminal_id":id,"cols":120,"rows":24}),
        ),
        ("sandbox_terminal_close", handle.clone()),
    ] {
        call_err(&mut reader, tool, payload).await?;
    }
    assert!(mock.emit_terminal_data(&id));
    assert_eq!(event(&mut reader, &id).await?["seq"], 1);
    assert_eq!(event(&mut writer, &id).await?["seq"], 1);
    let detached = call_ok(&mut writer, "sandbox_terminal_detach", handle.clone()).await?;
    assert_eq!(detached["outcome"], "done");
    call_err(&mut writer, "sandbox_terminal_input", input.clone()).await?;
    assert_eq!(mock.terminal_ops().len(), 1);
    attach(&mut next, &id, false).await?;
    assert_eq!(event(&mut next, &id).await?["seq"], 1);
    call_ok(&mut next, "sandbox_terminal_input", input).await?;
    call_ok(&mut next, "sandbox_terminal_close", handle).await?;
    assert_eq!(
        event(&mut reader, &id).await?,
        json!({"type":"exit","seq":2,"exit_code":0})
    );
    assert_eq!(mock.terminal_ops().len(), 3);
    Ok(())
}

#[tokio::test]
async fn a_stale_replay_cursor_receives_resync_before_the_retained_suffix_and_live_output() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let addr = gateway(mock.clone()).await?;
    let mut owner = connect(addr, "owner").await?;
    let id = open(&mut owner).await?;
    for seq in 1..=66 {
        assert!(mock.emit_terminal_data(&id));
        assert_eq!(event(&mut owner, &id).await?["seq"], seq);
    }
    let mut viewer = connect(addr, "owner").await?;
    attach(&mut viewer, &id, true).await?;
    let reset = event(&mut viewer, &id).await?;
    assert_eq!(reset["type"], "resync");
    let start = reset["from_seq"].as_u64().ok_or("missing replay position")?;
    assert!((2..=66).contains(&start));
    assert!(mock.emit_terminal_data(&id));
    for seq in start..=67 {
        assert_eq!(event(&mut viewer, &id).await?["seq"], seq);
    }
    call_ok(&mut owner, "sandbox_terminal_close", json!({"terminal_id":id})).await?;
    Ok(())
}

#[tokio::test]
async fn competing_devices_resume_at_the_requested_position_with_one_writer() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let addr = gateway(mock.clone()).await?;
    let mut owner = connect(addr, "owner").await?;
    let id = open(&mut owner).await?;
    for seq in 1..=2 {
        assert!(mock.emit_terminal_data(&id));
        assert_eq!(event(&mut owner, &id).await?["seq"], seq);
    }
    call_ok(&mut owner, "sandbox_terminal_detach", json!({"terminal_id":id})).await?;
    let mut left = connect(addr, "owner").await?;
    let mut right = connect(addr, "owner").await?;
    let request = json!({"lease_id":"lease-test","terminal_id":id,"resume_from":1});
    let (a, b) = tokio::join!(
        support::call(&mut left, "sandbox_terminal_attach", request.clone()),
        support::call(&mut right, "sandbox_terminal_attach", request),
    );
    let (a, b) = (a?, b?);
    let (writer, denied) = match (a["result"]["outcome"].as_str(), b["result"]["outcome"].as_str()) {
        (Some("opened"), None) if b["error"]["code"].is_string() => (&mut left, &mut right),
        (None, Some("opened")) if a["error"]["code"].is_string() => (&mut right, &mut left),
        _ => return Err(format!("expected a single writer, got {a} and {b}").into()),
    };
    assert_eq!(event(writer, &id).await?["seq"], 2);
    let input = json!({"terminal_id":id,"data":"eA=="});
    call_err(denied, "sandbox_terminal_input", input.clone()).await?;
    call_ok(writer, "sandbox_terminal_input", input).await?;
    call_ok(writer, "sandbox_terminal_close", json!({"terminal_id":id})).await?;
    assert_eq!(mock.terminal_ops().len(), 3);
    Ok(())
}

#[tokio::test]
async fn an_invalid_cursor_does_not_claim_the_writer_or_start_a_replacement() -> TestResult {
    let mock = Arc::new(MockSandboxBackend::new());
    let addr = gateway(mock.clone()).await?;
    let mut socket = connect(addr, "owner").await?;
    let id = open(&mut socket).await?;
    call_ok(&mut socket, "sandbox_terminal_detach", json!({"terminal_id":id})).await?;
    call_err(
        &mut socket,
        "sandbox_terminal_attach",
        json!({"lease_id":"lease-test","terminal_id":id,"resume_from":u64::MAX}),
    )
    .await?;
    let mut viewer = connect(addr, "owner").await?;
    attach(&mut viewer, &id, true).await?;
    call_err(&mut viewer, "sandbox_terminal_close", json!({"terminal_id":id})).await?;
    let handle = json!({"lease_id":"lease-test","terminal_id":id});
    call_ok(&mut socket, "sandbox_terminal_attach", handle.clone()).await?;
    assert_eq!(event(&mut socket, &id).await?["seq"], 0);
    call_ok(&mut socket, "sandbox_terminal_close", json!({"terminal_id":id})).await?;
    assert_eq!(event(&mut viewer, &id).await?["type"], "exit");
    call_err(&mut socket, "sandbox_terminal_attach", handle).await?;
    assert_eq!(mock.terminal_ops().len(), 2);
    Ok(())
}

#[tokio::test]
async fn lost_gateway_runtime_recovers_only_its_live_terminals_through_jetstream() -> TestResult {
    use std::time::Duration;
    use trogon_nats::test_support::JetStreamTestServer;
    use trogon_sandbox_ws_gateway::NatsKvSessionStore;

    let server = JetStreamTestServer::start().await;
    let mock = Arc::new(MockSandboxBackend::new());
    let mut first = authority(mock.clone()).await?;
    first.sessions = Arc::new(NatsKvSessionStore::new(server.jetstream().await, first.session_ttl).await?);
    let (ready, address) = tokio::sync::oneshot::channel();
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    // Dropping the isolated runtime kills socket and directory tasks without a graceful detach.
    let runtime = tokio::task::spawn_blocking(move || -> Result<(), String> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(async move {
                let addr = serve(first).await.map_err(|e| e.to_string())?;
                let _ = ready.send(addr);
                let _ = stopped.await;
                Ok(())
            })
    });
    let mut original = connect(address.await?, "owner").await?;
    let id = open(&mut original).await?;
    let missing = open(&mut original).await?;
    let raced = open(&mut original).await?;
    let expired = open(&mut original).await?;
    assert!(mock.emit_terminal_data(&id));
    assert!(mock.emit_terminal_data(&id));
    assert_eq!(event(&mut original, &id).await?["seq"], 1);
    assert_eq!(event(&mut original, &id).await?["seq"], 2);

    let mut next = authority(mock.clone()).await?;
    next.sessions = Arc::new(NatsKvSessionStore::new(server.jetstream().await, next.session_ttl).await?);
    let store = next.sessions.terminal_bucket().ok_or("missing terminal bucket")?;
    let other = serve(next.clone()).await?;
    let addr = serve(next).await?;
    let mut writer = connect(addr, "owner").await?;
    let handle = json!({"lease_id":"lease-test","terminal_id":id,"resume_from":0});
    call_err(&mut writer, "sandbox_terminal_attach", handle.clone()).await?;
    let _ = shutdown.send(());
    runtime.await??;
    drop(original);

    tokio::time::sleep(Duration::from_secs(8)).await;
    for (label, lease) in [
        ("peer", "lease-test"),
        ("outsider", "lease-test"),
        ("owner", "lease-other"),
    ] {
        let mut socket = connect(addr, label).await?;
        call_err(
            &mut socket,
            "sandbox_terminal_attach",
            json!({"lease_id":lease,"terminal_id":id,"read_only":true}),
        )
        .await?;
    }
    let bytes = store.get(&expired).await?.ok_or("missing binding")?;
    let mut binding: Value = serde_json::from_slice(&bytes)?;
    assert!(binding.get("api_key").is_none());
    binding["expires_at"] = json!(0);
    store.put(&expired, serde_json::to_vec(&binding)?.into()).await?;
    call_err(
        &mut writer,
        "sandbox_terminal_attach",
        json!({"lease_id":"lease-test","terminal_id":expired}),
    )
    .await?;
    assert_eq!(mock.terminal_subscriptions().len(), 4);
    mock.set_terminal_fault(Some(support::TerminalFault::Denied));
    call_err(&mut writer, "sandbox_terminal_attach", handle.clone()).await?;
    mock.set_terminal_fault(None);
    let mut viewer = connect(addr, "owner").await?;
    attach(&mut viewer, &id, true).await?;
    assert_eq!(event(&mut viewer, &id).await?, json!({"type":"resync","from_seq":2}));
    assert_eq!(event(&mut viewer, &id).await?["seq"], 2);
    let input = json!({"terminal_id":id,"data":"eA=="});
    call_err(&mut viewer, "sandbox_terminal_input", input.clone()).await?;
    attach(&mut writer, &id, false).await?;
    assert_eq!(event(&mut writer, &id).await?["type"], "resync");
    assert_eq!(event(&mut writer, &id).await?["seq"], 2);
    let mut rival = connect(other, "owner").await?;
    call_err(&mut rival, "sandbox_terminal_attach", handle.clone()).await?;
    call_ok(&mut writer, "sandbox_terminal_input", input).await?;
    assert!(mock.emit_terminal_data(&id));
    assert_eq!(event(&mut writer, &id).await?["seq"], 3);
    call_ok(&mut writer, "sandbox_terminal_close", json!({"terminal_id":id})).await?;
    call_err(&mut rival, "sandbox_terminal_attach", handle).await?;

    let revision = store.entry(&raced).await?.ok_or("missing original revision")?.revision;
    let request = json!({"lease_id":"lease-test","terminal_id":raced,"resume_from":0});
    let (a, b) = tokio::join!(
        support::call(&mut writer, "sandbox_terminal_attach", request.clone()),
        support::call(&mut rival, "sandbox_terminal_attach", request)
    );
    let a_won = a?["result"]["outcome"] == "opened";
    assert_ne!(a_won, b?["result"]["outcome"] == "opened");
    assert!(store.delete_expect_revision(&raced, Some(revision)).await.is_err());
    let winner = if a_won { &mut writer } else { &mut rival };
    call_ok(winner, "sandbox_terminal_close", json!({"terminal_id":raced})).await?;

    mock.set_terminal_fault(Some(support::TerminalFault::Failed));
    let lost = json!({"lease_id":"lease-test","terminal_id":missing});
    call_err(&mut writer, "sandbox_terminal_attach", lost.clone()).await?;
    mock.set_terminal_fault(None);
    call_err(&mut writer, "sandbox_terminal_attach", lost).await?;
    assert_eq!(
        mock.terminal_ops()
            .iter()
            .filter(|(_, _, op)| matches!(op, TerminalOp::Open { .. }))
            .count(),
        4
    );
    assert_eq!(
        mock.terminal_ops()
            .iter()
            .filter(|(_, _, op)| matches!(op, TerminalOp::Attach { .. }))
            .count(),
        4
    );
    Ok(())
}
