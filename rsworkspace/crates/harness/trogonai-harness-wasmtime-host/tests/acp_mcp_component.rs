//! Built core coverage for the host-owned MCP product boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{stream, task::AtomicWaker};
use support::required_component;
use tokio::io::{AsyncRead, ReadBuf};
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_host::memory::{FixedClock, ScriptedAction, ScriptedSandbox};
use trogonai_harness_host::script_sandbox::{ScriptLimits, ScriptSandbox};
use trogonai_harness_host::{ScriptRequest, ToolRequest};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{
    ContentHash, Credential, FinishReason, Message, ModelId, ProviderCompletion, ProviderId, ProviderUsage, ToolCall,
    ToolCallId, ToolName, ToolStatus,
};
use trogonai_harness_wasmtime_host::mcp_broker::{
    BrokerReply, BrokerRequest, McpBrokerHandle, McpBrokerOwner, OwnerChangeEvent, OwnerOperationEvent,
    OwnerSelectedTool, SelectionId,
};
use trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::{client, types};
use trogonai_harness_wasmtime_host::mcp_events::EventSink;
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostProviderLease, HostProviderService, HostState, HostStores, LeaseGeneration,
    NativeCapabilityOptions, ProviderLeaseBinding, StoreScope, core, core_linker, engine, store,
};
use wasmtime::component::{Component, HasSelf, Resource, Source, StreamConsumer, StreamResult};
use wasmtime::{Store, StoreContextMut};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_lists_selects_calls_and_cancels_through_the_injected_owner() -> anyhow::Result<()> {
    injected_owner_scenario(OwnerScenario::Cancel).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_eof_reclaims_mcp_watches_before_store_drop_without_cancelling_a_sibling() -> anyhow::Result<()> {
    injected_owner_scenario(OwnerScenario::WatchLifetime).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_retries_unadmitted_mcp_watches_without_duplicating_live_subscriptions() -> anyhow::Result<()> {
    injected_owner_scenario(OwnerScenario::WatchRetry).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_cancels_pending_mcp_setup_then_retries_without_reviving_watches() -> anyhow::Result<()> {
    injected_owner_scenario(OwnerScenario::WatchSetupCancel).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_eof_drops_pending_mcp_setup_before_store_drop_without_cancelling_a_sibling() -> anyhow::Result<()> {
    injected_owner_scenario(OwnerScenario::WatchSetupEof).await
}

/// A code-mode program's call reaches the same owner, through the host's
/// script sandbox, and its result comes back to the model inside the program's.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_runs_a_code_mode_program_whose_call_reaches_the_injected_owner() -> anyhow::Result<()> {
    injected_owner_scenario(OwnerScenario::CodeMode).await
}

/// The same program, run by the real QuickJS sandbox component.
#[tokio::test]
#[ignore = "needs target/components/trogonai-script-sandbox.wasm; run mise run harness:component-script-sandbox"]
async fn built_core_runs_a_real_javascript_program_whose_call_reaches_the_injected_owner() -> anyhow::Result<()> {
    injected_owner_scenario(OwnerScenario::CodeModeQuickJs).await
}

#[derive(Clone, Copy)]
enum OwnerScenario {
    Cancel,
    CodeMode,
    CodeModeQuickJs,
    WatchLifetime,
    WatchRetry,
    WatchSetupCancel,
    WatchSetupEof,
}

async fn injected_owner_scenario(scenario: OwnerScenario) -> anyhow::Result<()> {
    let watch_lifetime = !matches!(scenario, OwnerScenario::Cancel);
    let setup_cancel = matches!(scenario, OwnerScenario::WatchSetupCancel);
    let setup_eof = matches!(scenario, OwnerScenario::WatchSetupEof);
    let retry_watch = matches!(scenario, OwnerScenario::WatchRetry | OwnerScenario::WatchSetupCancel);
    let setup_probe = (setup_cancel || setup_eof).then(|| Arc::new(SetupAdmissionProbe::default()));
    let path = required_component("trogonai-core.wasm").expect("component required");
    let (broker, mut owner) = McpBrokerHandle::channel(capacity(8), capacity(8));
    let provider_backend = Arc::new(McpScenario::new(scenario));
    let provider = provider_service(provider_backend.clone());
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let retained_watches = Arc::new(Mutex::new(Vec::new()));
    let watch_probe = if watch_lifetime {
        Some(WatchLifetimeProbe {
            watches: retained_watches.clone(),
            sibling: sibling_watch(&broker, &mut owner).await?,
            provider: provider_backend.clone(),
            input: control.clone(),
            setup: setup_probe.clone(),
        })
    } else {
        None
    };
    let run = run_core(
        &path,
        provider,
        broker,
        input,
        output.clone(),
        watch_probe,
        script_sandbox(scenario),
    );

    let client = async {
        let result = async {
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}));
        wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{"_meta":{"trogonai":{"hooks":{}}}}}),
        );
        let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
        let session_id = response(&frames, "new")["result"]["sessionId"]
            .as_str()
            .expect("session id")
            .to_owned();
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"mode","method":"session/set_mode","params":{"sessionId":session_id,"modeId":"ask"}}));
        wait_for_output(&output, |frames| has_response(frames, "mode")).await?;
        let prompt_id = if setup_probe.is_some() { "setup-prompt" } else { "prompt" };
        control.send(serde_json::json!({"jsonrpc":"2.0","id":prompt_id,"method":"session/prompt","params":{"sessionId":session_id,"prompt":[{"type":"text","text":"use docs"}]}}));
        if let Some(setup) = &setup_probe {
            tokio::time::timeout(Duration::from_secs(20), async {
                while setup.held.lock().expect("held B admission").is_none() {
                    control.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.expect("setup must reach B admission after admitting A");
            setup.assert_pending(&provider_backend, &retained_watches);
            let frames = parse_output(&output)?;
            assert!(!has_response(&frames, "setup-prompt"));
            assert!(!frames.iter().any(|frame| frame["method"] == "session/request_permission"));
            if setup_eof {
                control.close();
                return Ok::<(), anyhow::Error>(());
            }
            control.send(serde_json::json!({"jsonrpc":"2.0","id":"setup-concurrent","method":"session/prompt","params":{"sessionId":session_id,"prompt":[{"type":"text","text":"overlapping setup"}]}}));
            let frames = drive_until_output(&control, &output, |frames| has_response(frames, "setup-concurrent")).await?;
            assert_eq!(response(&frames, "setup-concurrent")["error"]["code"], -32600);
            assert_eq!(response(&frames, "setup-concurrent")["error"]["message"], "Prompt already in progress");
            setup.assert_pending(&provider_backend, &retained_watches);
            control.send(serde_json::json!({"jsonrpc":"2.0","id":"cancel-setup","method":"session/cancel","params":{"sessionId":session_id}}));
            let frames = drive_until_output(&control, &output, |frames| has_response(frames, "cancel-setup")).await?;
            assert!(response(&frames, "cancel-setup").get("error").is_none());
            assert_eq!(response(&frames, "cancel-setup")["result"], serde_json::Value::Null);
            setup.cancel_acknowledged.store(true, Ordering::SeqCst);
            let cancelled = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let frames = parse_output(&output).expect("ACP output frames");
                    if has_response(&frames, "setup-prompt") {
                        assert_eq!(response(&frames, "setup-prompt")["result"]["stopReason"], "cancelled");
                        if setup.was_dropped() {
                            break;
                        }
                    }
                    control.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await;
            if cancelled.is_err() {
                assert!(setup.cancel_acknowledged.load(Ordering::SeqCst));
                assert_eq!(provider_backend.calls.load(Ordering::SeqCst), 1);
                setup.assert_a_live(&retained_watches);
                panic!("MCP_SETUP_CANCEL_DID_NOT_DROP_ADMISSION: processed ACP cancel must finish setup-prompt as cancelled and drop pending B while its owner reply and sink remain retained; B_dropped={}", setup.was_dropped());
            }
            setup.assert_dropped();
            setup.assert_a_live(&retained_watches);
            assert_eq!(*setup.attempts.lock().expect("watch attempts"), [1, 1]);
            assert_eq!(provider_backend.calls.load(Ordering::SeqCst), 1);
            control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session_id,"prompt":[{"type":"text","text":"retry docs"}]}}));
        }
        // Every question is answered once: a code-mode program asks about
        // itself and then about the call it makes.
        let mut answered = std::collections::BTreeSet::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            while !provider_backend.dynamic_started.load(Ordering::SeqCst) {
                if let Ok(frames) = parse_output(&output) {
                    for request in frames
                        .iter()
                        .filter(|frame| frame["method"] == "session/request_permission")
                    {
                        if answered.insert(request["id"].to_string()) {
                            control.send(serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": request["id"].clone(),
                                "result": {
                                    "outcome": {
                                        "outcome": "selected",
                                        "optionId": "allow_once"
                                    }
                                }
                            }));
                        }
                    }
                }
                control.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "dynamic MCP call did not start; frames={:?}",
                parse_output(&output)
            )
        })?;
        if watch_lifetime {
            assert!(!answered.is_empty(), "the dynamic call must have permission");
            drive_until_output(&control, &output, |frames| has_response(frames, "prompt")).await?;
            let watches = retained_watches.lock().expect("guest watch sinks");
            assert!(!watches.is_empty(), "guest must own an admitted watch before EOF");
            if retry_watch {
                assert_eq!(watches.len(), 2, "A and B must both remain admitted before EOF");
            }
            assert!(watches.iter().all(|sink| !sink.cancellation().is_cancelled()));
        } else {
            control.send(serde_json::json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session_id}}));
            drive_until_output(&control, &output, |frames| has_response(frames, "prompt")).await?;
        }
        Ok::<(), anyhow::Error>(())
        }
        .await;
        control.close();
        result
    };

    let owner_backend = provider_backend.clone();
    let owner_output = output.clone();
    let owner_watches = retained_watches.clone();
    let native = async {
        let mut saw_list = false;
        let mut selects = 0usize;
        let mut watches = Vec::new();
        let mut watch_attempts = [0usize; 2];
        let mut rejected_watches = Vec::new();
        loop {
            let next = async {
                if let Some(setup) = &setup_probe {
                    tokio::select! {
                        command = owner.recv() => command,
                        () = async {
                            while !setup.finished.load(Ordering::SeqCst) {
                                tokio::time::sleep(Duration::from_millis(5)).await;
                            }
                        } => None,
                    }
                } else {
                    owner.recv().await
                }
            };
            let command = tokio::time::timeout(Duration::from_secs(20), next)
                .await
                .map_err(|_| {
                    if let Some(setup) = &setup_probe
                        && setup_cancel
                        && setup.cancel_acknowledged.load(Ordering::SeqCst)
                        && owner_backend.calls.load(Ordering::SeqCst) == 1
                    {
                        setup.assert_pending(&owner_backend, &owner_watches);
                        panic!("MCP_SETUP_CANCEL_DID_NOT_DROP_ADMISSION: ACP cancel was acknowledged while A is live, B's owner reply remains open, and no cancelled prompt outcome or retry arrived");
                    }
                    anyhow::anyhow!("timed out waiting for guest MCP command")
                })?;
            let Some(command) = command else {
                let setup = setup_probe
                    .as_ref()
                    .expect("setup owner must stay alive until EOF checks");
                assert!(setup.finished.load(Ordering::SeqCst));
                assert_eq!(watch_attempts, if setup_eof { [1, 1] } else { [1, 2] });
                assert_eq!(
                    owner_backend.calls.load(Ordering::SeqCst),
                    owner_backend.expected_calls()
                );
                if setup_eof {
                    assert!(!saw_list);
                    assert_eq!(selects, 0);
                }
                setup.assert_dropped();
                break Ok::<(), anyhow::Error>(());
            };
            let (request, reply) = command.into_parts();
            eprintln!("owner request: {}", request_name(&request));
            match request {
                BrokerRequest::Configured => {
                    let servers = if retry_watch || setup_eof {
                        let mut control_server = configured_server();
                        control_server.id.value = "control".into();
                        control_server.capabilities.tools = false;
                        vec![control_server, configured_server()]
                    } else {
                        vec![configured_server()]
                    };
                    assert!(reply.send(Ok(BrokerReply::Configured(servers))).is_ok());
                }
                BrokerRequest::ListTools { server, cursor } => {
                    if retry_watch {
                        assert_eq!(
                            owner_backend.calls.load(Ordering::SeqCst),
                            2,
                            "catalog access must be driven by the second public selection"
                        );
                        let admitted = owner_watches.lock().expect("guest watch sinks");
                        assert!(
                            !admitted.is_empty(),
                            "A must have been admitted before the retry oracle"
                        );
                        assert!(
                            admitted.iter().all(|sink| !sink.cancellation().is_cancelled()),
                            "admitted watches must survive the selection retry"
                        );
                        assert_eq!(
                            watch_attempts,
                            [1, 2],
                            "MCP_WATCH_PARTIAL_ADMISSION_NOT_RETRIED: the second public selection must retry B without duplicating A"
                        );
                    }
                    assert_eq!(server.value, "docs");
                    assert!(cursor.is_none());
                    saw_list = true;
                    let _ = reply.send(Ok(BrokerReply::Tools(tool_page())));
                }
                BrokerRequest::Watch { events, server, filter } => {
                    if retry_watch || setup_eof {
                        assert!(matches!(
                            filter.catalogs.as_slice(),
                            [
                                client::CatalogKind::Tools,
                                client::CatalogKind::Resources,
                                client::CatalogKind::Templates,
                                client::CatalogKind::Prompts,
                            ]
                        ));
                        assert!(filter.resource_uris.is_empty());
                        match server.value.as_str() {
                            "control" => {
                                watch_attempts[0] += 1;
                                assert_eq!(watch_attempts, [1, 0], "A must not be duplicated");
                                if let Some(setup) = &setup_probe {
                                    *setup.attempts.lock().expect("watch attempts") = watch_attempts;
                                }
                            }
                            "docs" => {
                                watch_attempts[1] += 1;
                                assert_eq!(watch_attempts[0], 1, "A must be admitted first");
                                assert!(watch_attempts[1] <= 2, "B must be admitted exactly once");
                                assert_eq!(
                                    owner_backend.calls.load(Ordering::SeqCst),
                                    watch_attempts[1],
                                    "each B attempt must come from its public selection step"
                                );
                                if let Some(setup) = &setup_probe {
                                    *setup.attempts.lock().expect("watch attempts") = watch_attempts;
                                    if watch_attempts[1] == 1 {
                                        assert!(
                                            setup
                                                .held
                                                .lock()
                                                .expect("held B admission")
                                                .replace(HeldSetupWatch { events, reply })
                                                .is_none()
                                        );
                                        continue;
                                    }
                                    assert!(!setup_eof, "EOF cannot start another B admission");
                                    assert!(setup.cancel_acknowledged.load(Ordering::SeqCst));
                                    setup.assert_dropped();
                                }
                                if watch_attempts[1] == 1 {
                                    assert!(reply.send(Err(client::BrokerError::Unavailable)).is_ok());
                                    rejected_watches.push(events);
                                    continue;
                                }
                                let admitted = owner_watches.lock().expect("guest watch sinks");
                                assert_eq!(admitted.len(), 1, "A must survive B's rejected admission");
                                assert!(admitted.iter().all(|sink| !sink.cancellation().is_cancelled()));
                                if setup_cancel {
                                    assert!(
                                        rejected_watches.is_empty(),
                                        "B must never be answered to force cancellation"
                                    );
                                } else {
                                    assert_eq!(rejected_watches.len(), 1);
                                    assert!(rejected_watches[0].cancellation().is_cancelled());
                                }
                                assert!(
                                    events
                                        .try_send(Ok(OwnerChangeEvent {
                                            server: client::ServerId { value: "docs".into() },
                                            connection_generation: 1,
                                            catalog_generation: 1,
                                            auth_generation: 1,
                                            value: client::Change::Invalidated,
                                        }))
                                        .is_ok()
                                );
                            }
                            other => panic!("unexpected watch server: {other}"),
                        }
                    } else {
                        assert_eq!(server.value, "docs");
                    }
                    assert!(reply.send(Ok(BrokerReply::Accepted)).is_ok());
                    if watch_lifetime {
                        owner_watches.lock().expect("guest watch sinks").push(events.clone());
                    }
                    watches.push(events);
                }
                BrokerRequest::SelectTool { server, name } => {
                    assert_eq!(server.value, "docs");
                    assert_eq!(name, "search");
                    selects += 1;
                    let catalog_generation = if selects == 1 { 1 } else { 2 };
                    if selects == 1 && !retry_watch {
                        let sink = watches.first().expect("session subscribed before select");
                        assert!(
                            sink.try_send(Ok(OwnerChangeEvent {
                                server: client::ServerId { value: "docs".into() },
                                connection_generation: 1,
                                catalog_generation: 2,
                                auth_generation: 1,
                                value: client::Change::Catalog(client::CatalogKind::Tools),
                            }))
                            .is_ok()
                        );
                    }
                    let selected = if retry_watch {
                        retry_selected_tool(catalog_generation)
                    } else {
                        selected_tool(catalog_generation)
                    };
                    assert!(reply.send(Ok(BrokerReply::Selected(Box::new(Some(selected))))).is_ok());
                }
                BrokerRequest::Validate {
                    selection,
                    arguments_json,
                } => {
                    if retry_watch {
                        assert_eq!(selection, SelectionId::new(7), "validation must use fresh authority");
                        assert_eq!(selects, 2, "B invalidation must force reselection before validation");
                    }
                    assert_eq!(arguments_json, "{}");
                    let _ = reply.send(Ok(BrokerReply::Validation(client::Validation::Valid)));
                }
                BrokerRequest::Call {
                    selection,
                    arguments_json,
                    meta,
                    events,
                    ..
                } => {
                    assert_eq!(selection, SelectionId::new(7));
                    assert_eq!(arguments_json, "{}");
                    assert!(
                        meta.idempotency_key.is_some_and(|key| !key.is_empty()),
                        "a brokered call carries its idempotency key"
                    );
                    assert_eq!(selects, 2, "a catalog change must drop the stale selection");
                    if retry_watch {
                        assert_eq!(watch_attempts, [1, 2]);
                        assert_eq!(owner_backend.calls.load(Ordering::SeqCst), 3);
                        assert_eq!(owner_watches.lock().expect("guest watch sinks").len(), 2);
                    }
                    let cancelled = events.cancellation();
                    let _ = reply.send(Ok(BrokerReply::Accepted));
                    assert!(
                        events
                            .try_send(Ok(OwnerOperationEvent::Progress(types::ProgressEvent {
                                token: "request".into(),
                                progress: 1.0,
                                total: None,
                                message: Some("indexing".into()),
                            })))
                            .is_ok()
                    );
                    assert!(
                        events
                            .try_send(Ok(OwnerOperationEvent::EngineRequest(ENGINE_HANDLE)))
                            .is_ok()
                    );
                    tokio::time::timeout(Duration::from_secs(20), async {
                        loop {
                            let bytes = owner_output.contents();
                            let text = String::from_utf8_lossy(&bytes);
                            if text.contains("indexing")
                                && text.contains(if retry_watch { "revoked" } else { "catalog changed" })
                                && text.contains("mcp.request")
                            {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "session did not observe MCP progress; output={}",
                            String::from_utf8_lossy(&owner_output.contents())
                        )
                    })?;
                    let hooks: Vec<_> = parse_output(&owner_output)?
                        .into_iter()
                        .filter(|frame| frame["method"] == "_libtrogonai/hook")
                        .map(|frame| frame["params"].clone())
                        .filter(|event| event["type"].as_str().is_some_and(|kind| kind.starts_with("mcp.")))
                        .collect();
                    let request = hooks
                        .iter()
                        .find(|event| event["type"] == "mcp.request")
                        .expect("brokered call reports its engine request");
                    assert_eq!(request["requestIdKind"], "engine", "{hooks:?}");
                    assert_eq!(request["requestId"], ENGINE_HANDLE, "{hooks:?}");
                    assert_eq!(request["server"], "docs", "{hooks:?}");
                    assert_eq!(request["tool"], "search", "{hooks:?}");
                    owner_backend.dynamic_started.store(true, Ordering::SeqCst);
                    if watch_lifetime {
                        assert!(
                            events
                                .try_send(Ok(OwnerOperationEvent::Completed(client::Response::Tool(
                                    types::ToolCallResult {
                                        status: types::CallStatus::Success,
                                        content: vec![types::Content {
                                            value: types::ContentValue::Text("docs result".into()),
                                            annotations_json: None,
                                            metadata_json: None,
                                        }],
                                        structured_json: None,
                                        metadata_json: None,
                                        is_error: false,
                                    }
                                ))))
                                .is_ok()
                        );
                    } else {
                        tokio::time::timeout(Duration::from_secs(20), cancelled.cancelled())
                            .await
                            .map_err(|_| anyhow::anyhow!("guest did not cancel the MCP call"))?;
                    }
                    assert!(saw_list);
                    if !setup_cancel {
                        break Ok::<(), anyhow::Error>(());
                    }
                }
                other => panic!("unexpected MCP command: {}", request_name(&other)),
            }
        }
    };

    let (run, client, native) = tokio::join!(run, client, native);
    client?;
    native?;
    let frames = run?;
    if setup_eof {
        assert!(
            !has_response(&frames, "setup-prompt"),
            "ACP EOF drops the in-flight prompt without publishing its result"
        );
    } else {
        assert_eq!(
            response(&frames, "prompt")["result"]["stopReason"],
            if watch_lifetime { "end_turn" } else { "cancelled" }
        );
        if setup_cancel {
            assert_eq!(response(&frames, "setup-prompt")["result"]["stopReason"], "cancelled");
        }
    }
    assert_eq!(
        provider_backend.calls.load(Ordering::SeqCst),
        provider_backend.expected_calls()
    );
    Ok(())
}

const ENGINE_HANDLE: u64 = 31337;

/// The sandbox a scenario's programs run in, if it runs any.
fn script_sandbox(scenario: OwnerScenario) -> Option<Arc<dyn ScriptSandbox>> {
    match scenario {
        // The program browses the host's catalogue before it calls.
        OwnerScenario::CodeMode => Some(Arc::new(ScriptedSandbox::new(vec![
            ScriptedAction::Ask(ScriptRequest::ListServers),
            ScriptedAction::Call(ToolRequest::new("mcp__docs__search", "{}")),
            ScriptedAction::ReturnAnswers,
        ]))),
        OwnerScenario::CodeModeQuickJs => {
            let path = support::component_artifact("trogonai-script-sandbox.wasm")
                .expect("the script sandbox component is built");
            Some(Arc::new(
                trogonai_harness_host_native::script_sandbox::WasmScriptSandbox::from_file(&path)
                    .expect("the script sandbox component loads"),
            ))
        }
        _ => None,
    }
}

fn capacity(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("non-zero capacity")
}

fn configured_server() -> client::ConfiguredServer {
    client::ConfiguredServer {
        id: client::ServerId { value: "docs".into() },
        state: client::ServerState::Ready,
        authentication: client::AuthenticationState::Ready,
        info: None,
        capabilities: types::Capabilities {
            tools: true,
            resources: false,
            resource_templates: false,
            prompts: false,
            completion: false,
            elicitation_form: false,
            elicitation_url: false,
            tools_list_changed: false,
            resources_list_changed: false,
            prompts_list_changed: false,
            resources_subscribe: false,
        },
    }
}

fn tool_page() -> types::ToolPage {
    types::ToolPage {
        tools: vec![types::McpTool {
            name: "search".into(),
            title: None,
            description: "Search docs".into(),
            input_schema_json: r#"{"type":"object"}"#.into(),
            output_schema_json: None,
            icons_json: None,
            annotations_json: None,
            metadata_json: None,
        }],
        next_cursor: None,
    }
}

fn selected_tool(catalog_generation: u64) -> OwnerSelectedTool {
    OwnerSelectedTool {
        id: SelectionId::new(7),
        info: client::SelectedToolInfo {
            advertised_name: "mcp__docs__search".into(),
            server: client::ServerId { value: "docs".into() },
            definition: tool_page().tools.remove(0),
            runtime_generation: 1,
            connection_generation: 1,
            catalog_generation,
            auth_generation: 1,
            authority_id: 1,
            definition_digest: ContentHash::of(b"docs-search").as_bytes().to_vec(),
        },
        advertisement: client::Advertisement::Selected(client::AdvertisementPayload {
            model_output: r#"{"name":"mcp__docs__search","description":"Search docs","inputSchema":{"type":"object"}}"#
                .into(),
            notice: None,
        }),
    }
}

fn retry_selected_tool(generation: u64) -> OwnerSelectedTool {
    let mut selected = selected_tool(generation);
    selected.id = SelectionId::new(if generation == 1 { 6 } else { 7 });
    selected.info.connection_generation = generation;
    selected.info.auth_generation = generation;
    selected.info.authority_id = generation;
    selected.info.definition_digest = ContentHash::of(if generation == 1 {
        b"docs-search-old"
    } else {
        b"docs-search-new"
    })
    .as_bytes()
    .to_vec();
    selected
}

fn request_name(request: &BrokerRequest) -> &'static str {
    match request {
        BrokerRequest::Configured => "configured",
        BrokerRequest::ListTools { .. } => "list-tools",
        BrokerRequest::SearchTools { .. } => "search-tools",
        BrokerRequest::SelectTool { .. } => "select-tool",
        BrokerRequest::Validate { .. } => "validate",
        BrokerRequest::Call { .. } => "call",
        BrokerRequest::Feature { .. } => "feature",
        BrokerRequest::Watch { .. } => "watch",
        BrokerRequest::Respond { .. } => "respond",
    }
}

async fn run_core(
    path: &Path,
    provider: Arc<HostProviderService>,
    broker: McpBrokerHandle,
    input: QueuedInput,
    output: MemoryOutputPipe,
    watch_probe: Option<WatchLifetimeProbe>,
    scripts: Option<Arc<dyn ScriptSandbox>>,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TROGONAI_AGENT_MAX_AGENT_STEPS", "4")
        .stdin(input)
        .stdout(output.clone())
        .build();
    let workspace = core::trogonstack::trogonai::workspace::WorkspaceInfo {
        root: "/workspace".into(),
        cwd: "/workspace".into(),
        home: "/home/trogonai".into(),
        git_available: false,
        ephemeral: true,
        permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
    };
    let state = HostState::native_with_wasi(
        HostStores::in_memory(),
        NativeCapabilityOptions::default().with_workspace_info(workspace),
        wasi,
    )
    .with_store_scope(StoreScope::isolated(
        WorkspaceRoot::new("/workspace").ok_or_else(|| anyhow::anyhow!("workspace root"))?,
    ))
    .with_provider_service(provider)
    .with_mcp_broker(broker);
    let state = match scripts {
        Some(sandbox) => state.with_script_sandbox(sandbox, ScriptLimits::default()),
        None => state,
    };
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let linker = core_linker(&engine)?;
    let mut store = store(&engine, state);
    let instance = core::Core::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    let options = core::exports::trogonstack::trogonai::core_lifecycle::Initialization {
        configuration: Some(br#"{"defaultModel":"openai/gpt-5"}"#.to_vec()),
    };
    store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core initialize failed: {error:?}"))?;
    let run = store.run_concurrent(async |accessor| lifecycle.call_run(accessor).await);
    let run = if let Some(probe) = &watch_probe {
        tokio::pin!(run);
        tokio::select! {
            result = &mut run => result,
            () = async {
                while !probe.input.state.closed.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            } => {
                tokio::time::timeout(Duration::from_secs(20), run).await
                    .map_err(|_| anyhow::anyhow!("core run did not return after ACP EOF"))?
            }
        }
    } else {
        run.await
    };
    run??.map_err(|error| anyhow::anyhow!("core run failed: {error:?}"))?;
    let shutdown = store.run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await);
    let shutdown = if watch_probe.is_some() {
        tokio::time::timeout(Duration::from_secs(20), shutdown)
            .await
            .map_err(|_| anyhow::anyhow!("core shutdown did not return after ACP EOF"))?
    } else {
        shutdown.await
    };
    shutdown??.map_err(|error| anyhow::anyhow!("core shutdown failed: {error:?}"))?;
    if let Some(mut probe) = watch_probe {
        let frames = parse_output(&output)?;
        if probe.provider.setup_eof {
            assert!(
                !has_response(&frames, "setup-prompt"),
                "EOF must not invent a prompt response"
            );
        } else {
            assert_eq!(response(&frames, "prompt")["result"]["stopReason"], "end_turn");
            if probe.provider.setup_cancel {
                assert_eq!(response(&frames, "setup-prompt")["result"]["stopReason"], "cancelled");
            }
        }
        assert_eq!(
            probe.provider.calls.load(Ordering::SeqCst),
            probe.provider.expected_calls()
        );
        let mut cancellations: Vec<_> = probe
            .watches
            .lock()
            .expect("guest watch sinks")
            .iter()
            .map(EventSink::cancellation)
            .collect();
        assert!(!cancellations.is_empty(), "cleanup requires an admitted guest watch");
        if let Some(setup) = &probe.setup {
            cancellations.push(
                setup
                    .held
                    .lock()
                    .expect("held B admission")
                    .as_ref()
                    .expect("pending B reached")
                    .events
                    .cancellation(),
            );
        }
        let cleanup = tokio::time::timeout(
            Duration::from_secs(10),
            store.run_concurrent(async |_| {
                for cancellation in &cancellations {
                    cancellation.cancelled().await;
                }
            }),
        )
        .await;
        probe.sibling.assert_usable().await?;
        cleanup.map_err(|_| {
            anyhow::anyhow!("MCP_WATCH_RETAINED_AFTER_CORE_EOF: guest watch did not cancel before Store destruction")
        })??;
        assert!(
            probe
                .watches
                .lock()
                .expect("guest watch sinks")
                .iter()
                .all(|sink| sink.cancellation().is_cancelled())
        );
        if let Some(setup) = &probe.setup {
            setup.assert_dropped();
            let watches = probe.watches.lock().expect("guest watch sinks");
            assert_eq!(watches.len(), if probe.provider.setup_eof { 1 } else { 2 });
            for sink in watches.iter() {
                assert!(
                    sink.try_send(Ok(setup_change())).is_err(),
                    "an EOF-reclaimed watch must not revive"
                );
            }
        }
        let sibling_cancel = probe.sibling.events.cancellation();
        drop(probe.sibling);
        assert!(
            sibling_cancel.is_cancelled(),
            "explicit sibling Store drop must release its watch"
        );
        if let Some(setup) = &probe.setup {
            setup.finished.store(true, Ordering::SeqCst);
        }
    }
    parse_output(&output)
}

type ChangeSink = EventSink<Result<OwnerChangeEvent, client::BrokerError>>;
type ChangeItem = Result<client::ChangeEvent, client::BrokerError>;

struct WatchLifetimeProbe {
    watches: Arc<Mutex<Vec<ChangeSink>>>,
    sibling: SiblingWatch,
    provider: Arc<McpScenario>,
    input: QueuedInputControl,
    setup: Option<Arc<SetupAdmissionProbe>>,
}

struct HeldSetupWatch {
    events: ChangeSink,
    reply: tokio::sync::oneshot::Sender<Result<BrokerReply, client::BrokerError>>,
}

#[derive(Default)]
struct SetupAdmissionProbe {
    held: Mutex<Option<HeldSetupWatch>>,
    attempts: Mutex<[usize; 2]>,
    cancel_acknowledged: AtomicBool,
    finished: AtomicBool,
}

impl SetupAdmissionProbe {
    fn assert_a_live(&self, watches: &Mutex<Vec<ChangeSink>>) {
        let watches = watches.lock().expect("guest watch sinks");
        assert_eq!(watches.len(), 1, "only A is admitted during pending B setup");
        assert!(
            !watches[0].cancellation().is_cancelled(),
            "A must survive setup cancellation"
        );
    }

    fn assert_pending(&self, provider: &McpScenario, watches: &Mutex<Vec<ChangeSink>>) {
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(*self.attempts.lock().expect("watch attempts"), [1, 1]);
        self.assert_a_live(watches);
        let held = self.held.lock().expect("held B admission");
        let held = held.as_ref().expect("B admission must be held");
        assert!(!held.reply.is_closed(), "B's admission receiver must still be pending");
        assert!(!held.events.cancellation().is_cancelled());
    }

    fn was_dropped(&self) -> bool {
        let held = self.held.lock().expect("held B admission");
        let held = held.as_ref().expect("B admission must be retained");
        held.reply.is_closed() && held.events.cancellation().is_cancelled()
    }

    fn assert_dropped(&self) {
        assert!(
            self.was_dropped(),
            "the retained B reply must observe receiver drop and its sink must be cancelled"
        );
        let held = self.held.lock().expect("held B admission");
        let held = held.as_ref().expect("B admission must be retained");
        assert!(
            held.events.try_send(Ok(setup_change())).is_err(),
            "a cancelled pending watch must not revive"
        );
    }
}

fn setup_change() -> OwnerChangeEvent {
    OwnerChangeEvent {
        server: client::ServerId { value: "docs".into() },
        connection_generation: 1,
        catalog_generation: 1,
        auth_generation: 1,
        value: client::Change::Invalidated,
    }
}

struct SiblingWatch {
    store: Store<HostState>,
    events: ChangeSink,
    observed: Arc<Mutex<Vec<ChangeItem>>>,
}

struct CollectChanges(Arc<Mutex<Vec<ChangeItem>>>);

impl StreamConsumer<HostState> for CollectChanges {
    type Item = ChangeItem;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, ChangeItem>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(1);
        source.read(store, &mut buffer)?;
        self.0.lock().expect("sibling changes").extend(buffer);
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

async fn sibling_watch(broker: &McpBrokerHandle, owner: &mut McpBrokerOwner) -> anyhow::Result<SiblingWatch> {
    let engine = engine()?;
    let mut store = store(&engine, HostState::default().with_mcp_broker(broker.clone()));
    let resource = store
        .run_concurrent(async |accessor| <HasSelf<HostState> as client::HostWithStore<HostState>>::open(accessor).await)
        .await?
        .map_err(|error| anyhow::anyhow!("sibling broker open failed: {error:?}"))?;
    let watch = store.run_concurrent(async |accessor| {
        <HasSelf<HostState> as client::HostBrokerWithStore<HostState>>::watch(
            accessor,
            Resource::new_borrow(resource.rep()),
            client::ServerId { value: "docs".into() },
            client::WatchFilter {
                catalogs: vec![client::CatalogKind::Tools],
                resource_uris: Vec::new(),
            },
        )
        .await
    });
    let native = async {
        let command = owner.recv().await.expect("sibling watch command");
        let (request, reply) = command.into_parts();
        let BrokerRequest::Watch { server, filter, events } = request else {
            panic!("expected sibling watch");
        };
        assert_eq!(server.value, "docs");
        assert!(matches!(filter.catalogs.as_slice(), [client::CatalogKind::Tools]));
        assert!(filter.resource_uris.is_empty());
        assert!(reply.send(Ok(BrokerReply::Accepted)).is_ok());
        events
    };
    let (reader, events) = tokio::time::timeout(Duration::from_secs(20), async { tokio::join!(watch, native) })
        .await
        .map_err(|_| anyhow::anyhow!("sibling watch was not admitted"))?;
    let reader = reader?.map_err(|error| anyhow::anyhow!("sibling watch failed: {error:?}"))?;
    let observed = Arc::new(Mutex::new(Vec::new()));
    reader.pipe(&mut store, CollectChanges(observed.clone()))?;
    let mut sibling = SiblingWatch {
        store,
        events,
        observed,
    };
    sibling.assert_usable().await?;
    Ok(sibling)
}

impl SiblingWatch {
    async fn assert_usable(&mut self) -> anyhow::Result<()> {
        assert!(
            !self.events.cancellation().is_cancelled(),
            "live sibling watch was cancelled"
        );
        let expected = self.observed.lock().expect("sibling changes").len() + 1;
        assert!(
            self.events
                .try_send(Ok(OwnerChangeEvent {
                    server: client::ServerId { value: "docs".into() },
                    connection_generation: 1,
                    catalog_generation: 2,
                    auth_generation: 1,
                    value: client::Change::Catalog(client::CatalogKind::Tools),
                }))
                .is_ok(),
            "live sibling must still accept catalog events"
        );
        let observed = self.observed.clone();
        tokio::time::timeout(
            Duration::from_secs(10),
            self.store.run_concurrent(async |_| {
                loop {
                    if observed.lock().expect("sibling changes").len() == expected {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }),
        )
        .await
        .map_err(|_| anyhow::anyhow!("live sibling did not read its catalog event"))??;
        let changes = self.observed.lock().expect("sibling changes");
        assert_eq!(changes.len(), expected);
        for (sequence, item) in changes.iter().enumerate() {
            let event = item.as_ref().expect("authorized sibling catalog event");
            assert_eq!(event.sequence, sequence as u64);
            assert_eq!(event.server.value, "docs");
            assert_eq!(event.connection_generation, 1);
            assert_eq!(event.catalog_generation, 2);
            assert_eq!(event.auth_generation, 1);
            assert!(matches!(
                event.value,
                client::Change::Catalog(client::CatalogKind::Tools)
            ));
        }
        assert!(!self.events.cancellation().is_cancelled());
        Ok(())
    }
}

struct McpScenario {
    credential: Credential,
    calls: AtomicUsize,
    dynamic_started: AtomicBool,
    finish_dynamic_call: bool,
    code_mode: bool,
    program_lists_servers: bool,
    retry_watch: bool,
    setup_cancel: bool,
    setup_eof: bool,
}

impl McpScenario {
    fn new(scenario: OwnerScenario) -> Self {
        Self {
            credential: Credential::new("host-rust-fixture-key").expect("credential"),
            calls: AtomicUsize::new(0),
            dynamic_started: AtomicBool::new(false),
            finish_dynamic_call: !matches!(scenario, OwnerScenario::Cancel),
            code_mode: matches!(scenario, OwnerScenario::CodeMode | OwnerScenario::CodeModeQuickJs),
            program_lists_servers: matches!(scenario, OwnerScenario::CodeMode),
            retry_watch: matches!(scenario, OwnerScenario::WatchRetry | OwnerScenario::WatchSetupCancel),
            setup_cancel: matches!(scenario, OwnerScenario::WatchSetupCancel),
            setup_eof: matches!(scenario, OwnerScenario::WatchSetupEof),
        }
    }

    fn expected_calls(&self) -> usize {
        if self.setup_eof {
            1
        } else if self.retry_watch {
            4
        } else if self.finish_dynamic_call {
            3
        } else {
            2
        }
    }
}

#[async_trait]
impl HostProviderBackend for McpScenario {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("openai/gpt-5").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        let _ = self.credential.expose();
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if self.setup_eof {
            assert_eq!(
                call, 0,
                "pending setup followed by EOF must not request another provider step"
            );
        }
        if self.retry_watch {
            assert!(
                call < 4,
                "the retry scenario must finish within the existing step budget"
            );
            if call == 1 {
                assert!(
                    request.selected_dynamic.is_empty(),
                    "failed selection must not advertise B"
                );
                if self.setup_cancel {
                    assert!(
                        !request.messages.iter().any(|message| matches!(message,
                            Message::ToolResult { tool_call_id, tool_name, status: ToolStatus::Success, .. }
                            if tool_call_id.as_str() == "select" && tool_name.as_str() == "mcp_select_tool"
                        )),
                        "cancelled setup must not retain a successful selection result"
                    );
                } else {
                    assert!(
                        request.messages.iter().any(|message| matches!(message,
                            Message::ToolResult { tool_call_id, tool_name, content, status: ToolStatus::Error, .. }
                            if tool_call_id.as_str() == "select"
                                && tool_name.as_str() == "mcp_select_tool"
                                && content.contains("Unavailable")
                        )),
                        "the first public selection must report B's admission rejection"
                    );
                }
            }
            if call == 2 {
                assert!(
                    request.messages.iter().any(|message| matches!(message,
                        Message::ToolResult { tool_call_id, tool_name, status: ToolStatus::Success, .. }
                        if tool_call_id.as_str() == "select-retry"
                            && tool_name.as_str() == "mcp_select_tool"
                    )),
                    "the second public selection must succeed"
                );
                let dynamic = request
                    .selected_dynamic
                    .iter()
                    .find(|tool| tool.name.as_str() == "mcp__docs__search")
                    .expect("successful retry must advertise B");
                let binding = dynamic.mcp_binding.as_ref().expect("fresh B publication binding");
                assert_eq!(binding.runtime_generation, 1);
                assert_eq!(binding.connection_generation, 2);
                assert_eq!(binding.catalog_generation, 2);
                assert_eq!(binding.auth_generation, 2);
                assert_eq!(binding.authority_id, 2);
                assert_eq!(binding.definition_digest, ContentHash::of(b"docs-search-new"));
            }
        }
        if self.code_mode && call == 2 {
            assert!(
                request.messages.iter().any(|message| matches!(message,
                    Message::ToolResult { tool_call_id, content, status: ToolStatus::Success, .. }
                    if tool_call_id.as_str() == "script"
                        && content.contains("docs result")
                        && content.contains("[mcp_run_script made 1 call: mcp__docs__search ok")
                )),
                "the program's result, holding the owner's answer, reaches the model: {:?}",
                request.messages
            );
            if self.program_lists_servers {
                assert!(
                    request.messages.iter().any(|message| matches!(message,
                        Message::ToolResult { tool_call_id, content, .. }
                        if tool_call_id.as_str() == "script"
                            && content.contains(r#"{"server":"docs","description":null,"tools":1}"#)
                    )),
                    "the host's catalogue, listed by the guest, reaches the program: {:?}",
                    request.messages
                );
            }
        }
        if self.finish_dynamic_call && !self.setup_eof && call == self.expected_calls() - 1 {
            return Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
                ProviderCompletion {
                    content: Some("docs complete".into()),
                    finish_reason: Some(FinishReason::Stop),
                    usage: ProviderUsage::default(),
                    ..ProviderCompletion::default()
                },
            )))])));
        }
        let tool = if call == 0 || (self.retry_watch && call == 1) {
            ToolCall::local(
                ToolCallId::new(if call == 0 { "select" } else { "select-retry" }).expect("call id"),
                ToolName::new("mcp_select_tool").expect("tool name"),
                r#"{"name":"mcp__docs__search"}"#.into(),
            )
        } else if self.code_mode {
            ToolCall::local(
                ToolCallId::new("script").expect("call id"),
                ToolName::new("mcp_run_script").expect("tool name"),
                r#"{"code":"return await mcp.call('mcp__docs__search', {});"}"#.into(),
            )
        } else {
            ToolCall::local(
                ToolCallId::new("dynamic").expect("call id"),
                ToolName::new("mcp__docs__search").expect("tool name"),
                "{}".into(),
            )
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            ProviderCompletion {
                tool_calls: vec![tool],
                finish_reason: Some(FinishReason::ToolCalls),
                usage: ProviderUsage::default(),
                ..ProviderCompletion::default()
            },
        )))])))
    }
}

fn provider_service(backend: Arc<McpScenario>) -> Arc<HostProviderService> {
    Arc::new(HostProviderService::new(
        ProviderId::Gateway,
        backend,
        HostProviderLease::new(ProviderLeaseBinding::new(
            ProviderId::Gateway,
            LeaseGeneration::new(1),
            None,
        )),
        Arc::new(FixedClock::new()),
    ))
}

#[derive(Clone, Default)]
struct QueuedInput {
    state: Arc<QueuedInputState>,
}

impl QueuedInput {
    fn control(&self) -> QueuedInputControl {
        QueuedInputControl {
            state: self.state.clone(),
        }
    }
}

impl IsTerminal for QueuedInput {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdinStream for QueuedInput {
    fn async_stream(&self) -> Box<dyn AsyncRead + Send + Sync> {
        Box::new(QueuedInputReader {
            state: self.state.clone(),
        })
    }
}

#[derive(Clone)]
struct QueuedInputControl {
    state: Arc<QueuedInputState>,
}

impl QueuedInputControl {
    fn send(&self, frame: serde_json::Value) {
        let mut bytes = self.state.bytes.lock().expect("input queue");
        bytes.extend(frame.to_string().bytes());
        bytes.push_back(b'\n');
        drop(bytes);
        self.state.waker.wake();
    }

    fn close(&self) {
        self.state.closed.store(true, Ordering::SeqCst);
        self.state.waker.wake();
    }
}

#[derive(Default)]
struct QueuedInputState {
    bytes: Mutex<VecDeque<u8>>,
    closed: AtomicBool,
    waker: AtomicWaker,
}

struct QueuedInputReader {
    state: Arc<QueuedInputState>,
}

impl AsyncRead for QueuedInputReader {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let read = |buffer: &mut ReadBuf<'_>| {
            let mut bytes = self.state.bytes.lock().expect("input queue");
            let count = bytes.len().min(buffer.remaining());
            if count > 0 {
                buffer.put_slice(&bytes.drain(..count).collect::<Vec<_>>());
            }
            count
        };
        if read(buffer) > 0 || self.state.closed.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        self.state.waker.register(context.waker());
        if read(buffer) > 0 || self.state.closed.load(Ordering::SeqCst) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}

fn parse_output(output: &MemoryOutputPipe) -> anyhow::Result<Vec<serde_json::Value>> {
    Ok(std::str::from_utf8(&output.contents())?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?)
}

async fn wait_for_output(
    output: &MemoryOutputPipe,
    ready: impl Fn(&[serde_json::Value]) -> bool,
) -> anyhow::Result<Vec<serde_json::Value>> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let frames = parse_output(output)?;
            if ready(&frames) {
                return Ok(frames);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out waiting for ACP output"))?
}

async fn drive_until_output(
    input: &QueuedInputControl,
    output: &MemoryOutputPipe,
    ready: impl Fn(&[serde_json::Value]) -> bool,
) -> anyhow::Result<Vec<serde_json::Value>> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let frames = parse_output(output)?;
            if ready(&frames) {
                return Ok(frames);
            }
            input.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("timed out driving ACP output"))?
}

fn has_response(frames: &[serde_json::Value], id: &str) -> bool {
    frames.iter().any(|frame| frame["id"] == id)
}

fn response<'a>(frames: &'a [serde_json::Value], id: &str) -> &'a serde_json::Value {
    frames
        .iter()
        .find(|frame| frame["id"] == id)
        .unwrap_or_else(|| panic!("missing {id}: {frames:?}"))
}
