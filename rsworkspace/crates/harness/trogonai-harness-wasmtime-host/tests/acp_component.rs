//! Built-component ACP transport and activation boundary coverage.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, atomic::AtomicBool};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use core::trogonstack::trogonai::workspace::{CapturedOutput, CommandResult};
use embed::exports::trogonstack::trogonai::agent::{Disposition, EmbeddedImage, InlineImage};
use futures_util::{stream, task::AtomicWaker};
use std::sync::atomic::AtomicU64;
use support::automatic_review::{cautious_verdict, is_review, reviewed_calls};
use support::required_component;
use tokio::io::{AsyncRead, ReadBuf};
use trogonai_harness_agent::context_contract::InitialContextInput;
use trogonai_harness_agent::project_context::DefaultContextProvider;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Environment, MapEnvironment};
use trogonai_harness_host_native::model_call_component::ModelCallComponent;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_session::DecodeLimits;
use trogonai_harness_session::durable_state_codec::decode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::runtime::{RestoredSession, SessionRuntime};
use trogonai_harness_types::chat::Message as ProviderMessage;
use trogonai_harness_types::{
    Credential, FinishReason, ModelId, ProviderCompletion, ProviderId, ProviderUsage, ToolCall, ToolCallId, ToolName,
};
use trogonai_harness_wasmtime_host::component_roles::hook::HookComponent;
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Observation, PermissionChoice, TurnOutcome,
};
use trogonai_harness_wasmtime_host::{
    DirectoryDefinitions, HostProviderBackend, HostProviderLease, HostProviderService, HostState, HostStores,
    LeaseGeneration, NativeCapabilityOptions, NativeWorkspaceExecutor, ProviderLeaseBinding, StoreScope, core,
    core_linker, engine, store,
};
use trogonai_harness_wasmtime_host::{HostLifecycleHooks, SessionBackend};
use trogonai_harness_wasmtime_host::{embed, embed_linker};
use wasmtime::component::Component;
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream};
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_without_workspace_metadata_persists_in_the_default_store_scope() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let stderr = MemoryOutputPipe::new(128 * 1024);
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .stdin(input)
        .stdout(output.clone())
        .stderr(stderr.clone())
        .build();
    let state = HostState::native_with_wasi(HostStores::in_memory(), NativeCapabilityOptions::default(), wasi)
        .with_provider_service(provider_service(Arc::new(ScenarioBackend::new())));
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
    let run = async {
        store
            .run_concurrent(async |accessor| lifecycle.call_run(accessor).await)
            .await??
            .map_err(|error| anyhow::anyhow!("core run failed: {error:?}"))
    };
    let client = async {
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        );
        let frames = wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
        anyhow::ensure!(
            response(&frames, "initialize")["result"].is_object(),
            "initialize must succeed: {:?}",
            response(&frames, "initialize")
        );
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
        let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
        anyhow::ensure!(
            response(&frames, "new")["result"]["sessionId"].is_string(),
            "session/new must persist its session: {:?}",
            response(&frames, "new")
        );
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"list","method":"session/list","params":{}}));
        wait_for_output(&output, |frames| has_response(frames, "list")).await?;
        control.close();
        Ok::<(), anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, client) })
        .await
        .map_err(|error| {
            anyhow::anyhow!(
                "{error}; frames={:?}; stderr={}",
                parse_output(&output),
                String::from_utf8_lossy(&stderr.contents())
            )
        })?
        .map_err(|error| {
            anyhow::anyhow!(
                "{error}; frames={:?}; stderr={}",
                parse_output(&output),
                String::from_utf8_lossy(&stderr.contents())
            )
        })?;
    store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core shutdown failed: {error:?}"))?;
    let frames = parse_output(&output)?;
    let created = response(&frames, "new");
    let session_id = created["result"]["sessionId"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("session/new must persist its session: {created}"))?;
    let persisted = store
        .data()
        .session_load(session_id.to_owned())
        .await
        .map_err(|error| anyhow::anyhow!("host session load failed: {error:?}"))?
        .ok_or_else(|| anyhow::anyhow!("the created session must be stored"))?;
    let state = decode_state(
        &trogonai_harness_wasmtime_host::durable_state_text(std::str::from_utf8(&persisted.value)?),
        DecodeLimits::default(),
    )?;
    assert_eq!(state.workspace_root.as_str(), "/workspace");
    assert_eq!(
        response(&frames, "list")["result"]["sessions"][0]["sessionId"],
        session_id
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_persists_lists_and_removes_without_guest_secret_bytes() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let stores = HostStores::in_memory();
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace"));
    let backend = Arc::new(ScenarioBackend::new());
    let provider = provider_service(backend.clone());
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let run = run_core_queued(
        &path,
        stores.clone(),
        scope.clone(),
        provider.clone(),
        "/workspace",
        false,
        input,
        output.clone(),
    );
    let client = async {
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        );
        wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
        let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
        let session_id = response(&frames, "new")["result"]["sessionId"]
            .as_str()
            .expect("session id");
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"model","method":"session/set_config_option","params":{"sessionId":session_id,"configId":"model","value":"test/alternate"}}));
        wait_for_output(&output, |frames| has_response(frames, "model")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"mode","method":"session/set_mode","params":{"sessionId":session_id,"modeId":"auto"}}));
        wait_for_output(&output, |frames| has_response(frames, "mode")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"list","method":"session/list","params":{}}));
        wait_for_output(&output, |frames| has_response(frames, "list")).await?;
        control.close();
        Ok::<(), anyhow::Error>(())
    };
    let (first, client) = tokio::join!(run, client);
    client?;
    let (first, _) = first?;
    let initialize = response(&first, "initialize");
    assert!(initialize["result"].is_object(), "{initialize}");
    let session_new = response(&first, "new");
    let session_id = session_new["result"]["sessionId"].as_str().expect("session id");
    let model_reply = response(&first, "model");
    assert!(model_reply.get("error").is_none(), "{model_reply}");
    let model = model_reply["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "model")
        .unwrap();
    assert_eq!(model["currentValue"], "test/alternate");
    let mode_reply = response(&first, "mode");
    assert!(mode_reply.get("error").is_none(), "{mode_reply}");
    assert_eq!(mode_reply["result"], serde_json::json!({}));
    assert_eq!(
        response(&first, "list")["result"]["sessions"].as_array().map(Vec::len),
        Some(1)
    );
    let persisted = stores.sessions.session_load(&scope, session_id.to_owned()).await;
    let persisted = persisted.expect("host store load succeeds").expect("stored session");
    let persisted_text = std::str::from_utf8(&persisted.value).expect("stored session is UTF-8");
    decode_state(
        &trogonai_harness_wasmtime_host::durable_state_text(persisted_text),
        DecodeLimits {
            max_history_turns: 100_000,
            max_value_bytes: 16 * 1024 * 1024,
        },
    )
    .expect("stored session decodes");
    let second_input = [
        serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        serde_json::json!({"jsonrpc":"2.0","id":"before-remove","method":"session/list","params":{}}),
        serde_json::json!({"jsonrpc":"2.0","id":"remove","method":"session/remove","params":{"sessionId":session_id}}),
        serde_json::json!({"jsonrpc":"2.0","id":"after-remove","method":"session/list","params":{}}),
    ]
    .into_iter()
    .map(|frame| frame.to_string())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    let second = run_core(&path, stores, scope, provider, "/workspace", &second_input).await?;
    assert_eq!(
        response(&second, "before-remove")["result"]["sessions"][0]["sessionId"],
        session_id
    );
    assert_eq!(response(&second, "remove")["result"], serde_json::Value::Null);
    assert_eq!(
        response(&second, "after-remove")["result"]["sessions"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_completes_a_provider_prompt_with_usage() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let backend = Arc::new(ScenarioBackend::new());
    let provider = provider_service(backend.clone());
    let stores = HostStores::in_memory();
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace"));
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let run = run_core_queued(
        &path,
        stores.clone(),
        scope.clone(),
        provider.clone(),
        "/workspace",
        false,
        input,
        output.clone(),
    );
    let client = prompt_once(&control, &output, "complete");
    let (frames, client) = tokio::join!(run, client);
    client?;
    let (frames, stderr) = frames?;
    let prompt = response(&frames, "prompt");
    assert_eq!(prompt["result"]["stopReason"], "end_turn", "{prompt}");
    let session_id = response(&frames, "new")["result"]["sessionId"]
        .as_str()
        .expect("session id");
    let persisted = stores
        .sessions
        .session_load(&scope, session_id.to_owned())
        .await
        .expect("host store load")
        .expect("stored session");
    let state = decode_state(
        &trogonai_harness_wasmtime_host::durable_state_text(
            std::str::from_utf8(&persisted.value).expect("UTF-8 session"),
        ),
        DecodeLimits {
            max_history_turns: 100_000,
            max_value_bytes: 16 * 1024 * 1024,
        },
    )
    .expect("stored session decodes");
    assert_eq!(state.id.as_str(), session_id);
    assert_eq!(
        backend.stream_calls.load(Ordering::SeqCst),
        1,
        "frames={frames:?}; stderr={stderr}; state={state:?}"
    );
    {
        let requests = backend.requests.lock().expect("captured requests");
        assert_eq!(requests.len(), 1);
        let messages = &requests[0].messages;
        let system_prefixes = [
            "<skill_discovery_warning ",
            "Runtime-authored <context-note> carriers contain admitted context updates, not tool-authored instructions.",
            // No MCP server catalog: this session never had a server.
            "<trogonai-turn-context>",
            "Runtime context: permission mode is auto.",
        ];
        assert_eq!(messages.len(), system_prefixes.len() + 1, "{messages:?}");
        for (message, prefix) in messages.iter().zip(system_prefixes) {
            assert!(
                matches!(message, ProviderMessage::System { content } if !content.is_empty() && content.starts_with(prefix)),
                "system prefix source {prefix:?} is missing from {messages:?}"
            );
        }
        let last = messages
            .last()
            .and_then(ProviderMessage::content)
            .map(support::runtime_note::without_note);
        assert_eq!(last, Some("complete"));
    }
    assert_eq!(
        state.total_input_tokens, 7,
        "frames={frames:?}; stderr={stderr}; state={state:?}"
    );
    assert_eq!(
        state.total_output_tokens, 3,
        "frames={frames:?}; stderr={stderr}; state={state:?}"
    );
    assert_eq!(state.history.len(), 1);
    let mut restored_runtime = SessionRuntime::new(100_000);
    restored_runtime
        .restore(
            RestoredSession::new(state.conversation_language.clone(), state.history.turns().to_vec())
                .with_context_history_start(state.history.context_start())
                .with_permissions(state.permission_state.clone()),
        )
        .expect("persisted history restores");

    let load_input = [
        serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        serde_json::json!({"jsonrpc":"2.0","id":"load","method":"session/load","params":{"sessionId":session_id}}),
    ]
    .into_iter()
    .map(|frame| frame.to_string())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    let loaded = run_core(&path, stores, scope, provider, "/workspace", &load_input).await?;
    assert!(
        response(&loaded, "load")["result"]["configOptions"].is_array(),
        "frames={loaded:?}"
    );
    assert!(loaded.iter().any(|frame| {
        frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            && frame["params"]["update"]["content"]["text"] == "host completion"
    }));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_runs_under_the_definition_parts_its_host_serves() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let definitions = tempfile::tempdir()?;
    std::fs::write(
        definitions.path().join("safety.md"),
        "# House rules\n\n- Never touch main.\n",
    )?;
    std::fs::write(definitions.path().join("turn-guidance.md"), "Answer in one sentence.\n")?;
    let workspace = core::trogonstack::trogonai::workspace::WorkspaceInfo {
        root: "/workspace".to_owned(),
        cwd: "/workspace".to_owned(),
        home: "/home/trogonai".to_owned(),
        git_available: false,
        ephemeral: true,
        permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
    };

    let (system_prompt, request) = first_request_under(
        &path,
        NativeCapabilityOptions::default().with_workspace_info(workspace),
        Some(definitions.path()),
        None,
    )
    .await?;

    assert!(system_prompt.starts_with("# Identity and context"), "{system_prompt}");
    assert!(
        system_prompt.contains("# House rules\n\n- Never touch main."),
        "{system_prompt}"
    );
    assert!(!system_prompt.contains("# Safety"), "{system_prompt}");
    assert!(request.contains("Answer in one sentence."));
    Ok(())
}

/// The core composed with the shipped definition runs the shipped prompt
/// although its host serves no definition: the prompt comes from inside the
/// composed component, not from the host.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core-builtin.wasm")]
#[tokio::test]
async fn core_composed_with_the_shipped_definition_runs_it_with_no_host_source() -> anyhow::Result<()> {
    let path = required_component("trogonai-core-builtin.wasm");

    let (system_prompt, request) = first_request_under(&path, NativeCapabilityOptions::default(), None, None).await?;

    let shipped = trogonai_harness_agent::builtin_prompt::AgentDefinition::builtin();
    assert_eq!(system_prompt, shipped.system_prompt());
    assert!(request.contains(shipped.policy().shared().turn_guidance()));
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built core and hook components")]
#[tokio::test]
async fn built_core_applies_host_lifecycle_and_model_call_policies_to_one_request() -> anyhow::Result<()> {
    let hook = HookComponent::load(
        &engine()?,
        required_component("trogonai-reference-hook.wasm"),
        Default::default(),
        trogonai_harness_host::CancelToken::new(),
        None,
    )
    .await?;
    let plugin = ModelCallComponent::from_bytes(trogonai_harness_host::model_call_plugin::fixture::component())?;
    let (system, request) = first_request_under(
        &required_component("trogonai-core.wasm"),
        NativeCapabilityOptions::default(),
        None,
        Some((HostLifecycleHooks::new(vec![hook])?, plugin)),
    )
    .await?;
    assert_eq!(system.matches(" +first").count(), 1, "{system}");
    assert_eq!(request.matches("plugin note").count(), 1, "{request}");
    Ok(())
}

/// Runs one prompt through the core at `path`, its host serving the
/// definition in `definitions` if any, and returns the system prompt and the
/// text of the first model request.
async fn first_request_under(
    path: &Path,
    capabilities: NativeCapabilityOptions,
    definitions: Option<&Path>,
    policies: Option<(HostLifecycleHooks, ModelCallComponent)>,
) -> anyhow::Result<(String, String)> {
    let backend = Arc::new(ScenarioBackend::new());
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let run = run_core_queued_with_capabilities(
        PreparedCoreComponent::from_file(path)?,
        HostStores::in_memory(),
        StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace")),
        provider_service(backend.clone()),
        CoreRunOptions {
            capabilities,
            max_steps: "1",
            definitions,
            policies,
        },
        input,
        output.clone(),
    );
    let client = prompt_once(&control, &output, "complete");
    let (frames, client) = tokio::join!(run, client);
    client?;
    let (frames, stderr) = frames?;
    assert_eq!(
        response(&frames, "prompt")["result"]["stopReason"],
        "end_turn",
        "stderr={stderr}"
    );
    let requests = backend.requests.lock().expect("captured requests");
    let Some(ProviderMessage::System { content: system_prompt }) = requests[0].messages.first() else {
        panic!("the request opens with no system prompt: {:?}", requests[0].messages);
    };
    Ok((system_prompt.clone(), request_text(&requests[0])))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_retries_a_typed_midstream_provider_failure_through_the_host_clock() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let backend = Arc::new(ScenarioBackend::with_scenario(Scenario::MidstreamFailure));
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let run = run_core_queued(
        &path,
        HostStores::in_memory(),
        StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace")),
        provider_service(backend.clone()),
        "/workspace",
        false,
        input,
        output.clone(),
    );
    let client = async {
        let driven = async {
            control.send(serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}));
            wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
            control.send(
                serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}),
            );
            let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
            let session_id = response(&frames, "new")["result"]["sessionId"]
                .as_str()
                .expect("session id")
                .to_owned();
            control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session_id,"prompt":[{"type":"text","text":"fail after starting"}]}}));
            drive_until_output(&control, &output, |frames| {
                has_provider_unavailable_retry(frames, 3)
            })
            .await?;
            control.send(serde_json::json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session_id}}));
            drive_until_output(&control, &output, |frames| has_response(frames, "prompt")).await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        control.close();
        driven
    };
    let (frames, client) = tokio::join!(run, client);
    client?;
    let (frames, stderr) = frames?;
    assert_eq!(
        response(&frames, "prompt")["result"]["stopReason"],
        "cancelled",
        "frames={frames:?}; stderr={stderr}"
    );
    assert!(frames.iter().any(|frame| {
        frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            && frame["params"]["update"]["content"]["text"] == "partial"
    }));
    assert!(has_provider_unavailable_retry(&frames, 3), "frames={frames:?}");
    assert_eq!(backend.stream_calls.load(Ordering::SeqCst), 3);
    Ok(())
}

fn has_provider_unavailable_retry(frames: &[serde_json::Value], attempt: u64) -> bool {
    frames.iter().any(|frame| {
        let recovery = &frame["params"]["update"]["_meta"]["trogonai"]["modelResponseRecovery"];
        recovery["state"] == "active"
            && recovery["kind"] == "auto_retry"
            && recovery["cause"] == "provider_unavailable"
            && recovery["attempt"] == attempt
    })
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_cancels_a_pending_provider_stream() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let backend = Arc::new(ScenarioBackend::with_scenario(Scenario::Pending));
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let run = run_core_queued(
        &path,
        HostStores::in_memory(),
        StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace")),
        provider_service(backend.clone()),
        "/workspace",
        false,
        input,
        output.clone(),
    );
    let client = async {
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        );
        wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
        let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
        let session_id = response(&frames, "new")["result"]["sessionId"]
            .as_str()
            .expect("session id")
            .to_owned();
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session_id,"prompt":[{"type":"text","text":"wait"}]}}));
        tokio::time::timeout(support::HANG_GUARD, async {
            while backend.stream_calls.load(Ordering::SeqCst) == 0 {
                control.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("provider stream was not started"))?;
        control.send(serde_json::json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session_id}}));
        drive_until_output(&control, &output, |frames| has_response(frames, "prompt")).await?;
        control.close();
        Ok::<(), anyhow::Error>(())
    };
    let (frames, client) = tokio::join!(run, client);
    client?;
    let (frames, stderr) = frames?;
    assert_eq!(
        response(&frames, "prompt")["result"]["stopReason"],
        "cancelled",
        "frames={frames:?}; stderr={stderr}"
    );
    assert_eq!(backend.stream_calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_opens_its_session_in_the_permission_mode_its_configuration_states() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let input = [
        serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}),
    ]
    .into_iter()
    .map(|frame| frame.to_string())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    // Without the key the session opens in the startup default, so a pass
    // below cannot come from `ask` happening to be that default.
    for (configuration, expected) in [
        (br#"{"defaultModel":"openai/gpt-5"}"#.as_slice(), "auto"),
        (
            br#"{"defaultModel":"openai/gpt-5","permissionMode":"ask"}"#.as_slice(),
            "ask",
        ),
    ] {
        let frames = run_core_configured(
            &path,
            HostStores::in_memory(),
            StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace")),
            provider_service(Arc::new(ScenarioBackend::new())),
            "/workspace",
            &input,
            configuration,
        )
        .await?;
        let created = response(&frames, "new");
        assert_eq!(created["result"]["modes"]["currentModeId"], expected, "{created}");
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_refuses_a_configuration_whose_permission_mode_names_no_mode() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let error = run_core_configured(
        &path,
        HostStores::in_memory(),
        StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace")),
        provider_service(Arc::new(ScenarioBackend::new())),
        "/workspace",
        "",
        br#"{"defaultModel":"openai/gpt-5","permissionMode":"everything"}"#,
    )
    .await
    .expect_err("an unknown mode must refuse initialize");
    assert!(error.to_string().contains("invalid-configuration"), "{error}");
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_checks_its_configuration_permission_rules_when_a_connection_initializes() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let input = [
        serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}),
    ]
    .into_iter()
    .map(|frame| frame.to_string())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";
    // The same deny serves a connection that can apply it and refuses one in
    // full access, where no rule applies: the refusal is the server's own
    // check seeing the rule, not the document being rejected.
    for (mode, refused) in [("ask", false), ("full-access", true)] {
        let configuration = serde_json::to_vec(&serde_json::json!({
            "defaultModel": "openai/gpt-5",
            "permissionMode": mode,
            "permissionRules": [{"permission": "edit", "pattern": "secrets/**", "action": "deny"}],
        }))?;
        let frames = run_core_configured(
            &path,
            HostStores::in_memory(),
            StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace")),
            provider_service(Arc::new(ScenarioBackend::new())),
            "/workspace",
            &input,
            &configuration,
        )
        .await?;
        if refused {
            let initialized = response(&frames, "initialize");
            assert!(
                initialized["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("DenyRuleIgnoredInFullAccess")),
                "{initialized}"
            );
        } else {
            let created = response(&frames, "new");
            assert!(created["result"]["sessionId"].is_string(), "{created}");
        }
    }
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_refuses_a_configuration_with_a_malformed_permission_rule() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let error = run_core_configured(
        &path,
        HostStores::in_memory(),
        StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace")),
        provider_service(Arc::new(ScenarioBackend::new())),
        "/workspace",
        "",
        br#"{"defaultModel":"openai/gpt-5","permissionRules":[{"permission":"edit","action":"deny"}]}"#,
    )
    .await
    .expect_err("a malformed rule must refuse initialize");
    assert!(error.to_string().contains("invalid-configuration"), "{error}");
    Ok(())
}

async fn run_core(
    path: &Path,
    stores: HostStores,
    scope: StoreScope,
    provider: Arc<HostProviderService>,
    workspace_root: &str,
    input: &str,
) -> anyhow::Result<Vec<serde_json::Value>> {
    run_core_configured(
        path,
        stores,
        scope,
        provider,
        workspace_root,
        input,
        br#"{"defaultModel":"openai/gpt-5"}"#,
    )
    .await
}

async fn run_core_configured(
    path: &Path,
    stores: HostStores,
    scope: StoreScope,
    provider: Arc<HostProviderService>,
    workspace_root: &str,
    input: &str,
    configuration: &[u8],
) -> anyhow::Result<Vec<serde_json::Value>> {
    let input = MemoryInputPipe::new(input.as_bytes().to_vec());
    let output = MemoryOutputPipe::new(512 * 1024);
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TROGONAI_AGENT_MAX_AGENT_STEPS", "1")
        .stdin(input)
        .stdout(output.clone())
        .build();
    let workspace = core::trogonstack::trogonai::workspace::WorkspaceInfo {
        root: workspace_root.to_owned(),
        cwd: workspace_root.to_owned(),
        home: "/home/trogonai".to_owned(),
        git_available: false,
        ephemeral: true,
        permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
    };
    let capabilities = NativeCapabilityOptions::default().with_workspace_info(workspace);
    let state = HostState::native_with_wasi(stores, capabilities, wasi)
        .with_store_scope(scope)
        .with_provider_service(provider);
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let linker = core_linker(&engine)?;
    let mut store = store(&engine, state);
    let instance = core::Core::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    let options = core::exports::trogonstack::trogonai::core_lifecycle::Initialization {
        configuration: Some(configuration.to_vec()),
    };
    store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core initialize failed: {error:?}"))?;
    store
        .run_concurrent(async |accessor| lifecycle.call_run(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core run failed: {error:?}"))?;
    store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core shutdown failed: {error:?}"))?;
    let output = output.contents();
    assert!(!output.windows(HOST_SECRET.len()).any(|window| window == HOST_SECRET));
    Ok(std::str::from_utf8(&output)?
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?)
}

struct CloseQueuedInputOnDrop(QueuedInputControl);

impl Drop for CloseQueuedInputOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[derive(Default)]
struct RecordingWorkspace {
    commands: Mutex<Vec<String>>,
}

impl NativeWorkspaceExecutor for RecordingWorkspace {
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Ok(Some(core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: "/workspace".to_owned(),
            cwd: "/workspace".to_owned(),
            home: "/home/trogonai".to_owned(),
            git_available: false,
            ephemeral: true,
            permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        }))
    }

    fn execute(
        &self,
        command: String,
        _timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        self.commands.lock().expect("workspace calls").push(command);
        let bytes = b"TROGONAI_COMPONENT_WORKSPACE_CONTROL\n".to_vec();
        Ok(CommandResult {
            exit_code: 0,
            stdout: CapturedOutput {
                total_bytes: bytes.len() as u64,
                bytes,
                truncated: false,
            },
            stderr: CapturedOutput {
                bytes: Vec::new(),
                total_bytes: 0,
                truncated: false,
            },
        })
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn persistent_shell_approval_built_core_refuses_an_unavailable_shell_before_workspace_execution()
-> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let prepared = PreparedCoreComponent::from_file(&path)?;
    let backend = Arc::new(ScenarioBackend::with_scenario(Scenario::WorkspaceThenUnsupportedShell));
    let workspace = Arc::new(RecordingWorkspace::default());
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(
            workspace
                .workspace_info()
                .expect("workspace info is available")
                .expect("workspace info"),
        )
        .with_workspace_executor(workspace.clone());
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let run = run_core_queued_with_capabilities(
        prepared,
        HostStores::in_memory(),
        StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("workspace")),
        provider_service(backend.clone()),
        CoreRunOptions {
            capabilities,
            max_steps: "4",
            definitions: None,
            policies: None,
        },
        input,
        output.clone(),
    );
    let close_on_client_exit = CloseQueuedInputOnDrop(control.clone());
    let client = async {
        let _close_on_client_exit = close_on_client_exit;
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        );
        wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
        let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
        let session_id = response(&frames, "new")["result"]["sessionId"]
            .as_str()
            .expect("session id");
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"mode","method":"session/set_mode","params":{"sessionId":session_id,"modeId":"ask"}}));
        wait_for_output(&output, |frames| has_response(frames, "mode")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session_id,"prompt":[{"type":"text","text":"Run the workspace control, then request the unavailable persistent shell."}]}}));
        let mut answered = Vec::new();
        tokio::time::timeout(support::HANG_GUARD, async {
            loop {
                let frames = parse_output(&output)?;
                let pending: Vec<_> = frames.iter().filter(|frame| {
                    frame["method"] == "session/request_permission"
                        && !answered.contains(&frame["id"])
                }).cloned().collect();
                for frame in pending {
                    let call = frame["params"]["toolCall"]["toolCallId"]
                        .as_str()
                        .expect("permission call id");
                    assert!(
                        call.starts_with("workspace-control-") || call == "unsupported-shell",
                        "unexpected approval: {frame}"
                    );
                    let option = frame["params"]["options"]
                        .as_array()
                        .and_then(|options| options.iter().find(|option| option["kind"] == "allow_once"))
                        .and_then(|option| option["optionId"].as_str())
                        .expect("one-time approval");
                    control.send(serde_json::json!({"jsonrpc":"2.0","id":frame["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}));
                    answered.push(frame["id"].clone());
                }
                if has_response(&frames, "prompt") {
                    break Ok::<(), anyhow::Error>(());
                }
                control.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("component shell refusal did not settle: {:?}", parse_output(&output)))??;
        control.close();
        Ok::<(), anyhow::Error>(())
    };
    let (run, client) = tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, client) })
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "component lifecycle and client did not settle within the combined bound: {:?}",
                parse_output(&output)
            )
        })?;
    client?;
    let (frames, stderr) = run?;
    let requests = backend.requests.lock().expect("captured requests");
    let inventory: Vec<_> = requests
        .iter()
        .map(|request| {
            serde_json::json!({
                "tools": request.tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
                "selected_dynamic": request.selected_dynamic.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
                "shell_refusal": request.messages.iter().find_map(|message| match message {
                    ProviderMessage::ToolResult { tool_call_id, tool_name, content, status, .. }
                        if tool_call_id.as_str() == "unsupported-shell" && tool_name.as_str() == "shell_session" => {
                            Some(serde_json::json!({"status":format!("{status:?}"),"content":content.chars().take(1024).collect::<String>()}))
                        }
                    _ => None,
                }),
            })
        })
        .collect();
    assert!(
        requests.iter().all(|request| {
            request
                .tools
                .iter()
                .all(|tool| !matches!(tool.name.as_str(), "shell" | "shell_session" | "terminal"))
                && request
                    .selected_dynamic
                    .iter()
                    .all(|tool| !matches!(tool.name.as_str(), "shell" | "shell_session" | "terminal"))
        }),
        "the actual component provider catalog must not offer persistent shell tools: {inventory:?}"
    );
    assert!(
        response(&frames, "prompt").get("error").is_none(),
        "{frames:?}; {stderr}"
    );
    assert_eq!(
        *workspace.commands.lock().expect("workspace calls"),
        vec!["true".to_owned()],
        "the positive control must execute exactly once; the unavailable shell must never reach the executor: {frames:?}; {stderr}"
    );
    assert!(
        requests.len() >= 3,
        "positive control and refusal must reach the model: {frames:?}; {stderr}"
    );
    let refusal = requests
        .iter()
        .flat_map(|request| &request.messages)
        .find_map(|message| match message {
            ProviderMessage::ToolResult {
                tool_call_id,
                tool_name,
                content,
                status,
                ..
            } if tool_call_id.as_str() == "unsupported-shell" && tool_name.as_str() == "shell_session" => {
                Some((content, status))
            }
            _ => None,
        })
        .expect("the model receives the exact unavailable shell result");
    let unavailable: serde_json::Value = serde_json::from_str(support::runtime_note::without_note(refusal.0))
        .unwrap_or_else(|error| panic!("the shell refusal must be structured JSON: {error}; {refusal:?}"));
    assert_eq!(unavailable["error"]["tool"], "shell", "{refusal:?}");
    assert_eq!(unavailable["error"]["code"], "unavailable", "{refusal:?}");
    assert_eq!(unavailable["error"]["retryable"], false, "{refusal:?}");
    assert_eq!(*refusal.1, trogonai_harness_types::ToolStatus::Error, "{refusal:?}");
    Ok(())
}

struct FileSearchNativePolicy {
    native: trogonai_harness_wasmtime_host::NativeHostPolicy,
    calls: Arc<Mutex<Vec<String>>>,
}

impl trogonai_harness_wasmtime_host::HostPolicy for FileSearchNativePolicy {
    fn config_access(&self) -> Result<(), core::trogonstack::trogonai::config_store::ConfigError> {
        self.native.config_access()
    }
    fn session_access(&self) -> Result<(), core::trogonstack::trogonai::session_store::SessionError> {
        self.native.session_access()
    }
    fn history_access(&self) -> Result<(), core::trogonstack::trogonai::prompt_history::HistoryError> {
        self.native.history_access()
    }
    fn result_store_access(&self) -> Result<(), core::trogonstack::trogonai::result_store::ResultStoreError> {
        self.native.result_store_access()
    }
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        self.native.workspace_info()
    }
    fn list_tools(
        &self,
    ) -> Result<
        Vec<core::trogonstack::trogonai::host_tools::Definition>,
        core::trogonstack::trogonai::host_tools::ToolError,
    > {
        self.native.list_tools()
    }
    // The workspace's file tools are tool components, called through an
    // admitted invocation; count each call there and let the roles serve it.
    fn call_tool_admitted(
        &self,
        request: core::trogonstack::trogonai::host_tools::ToolCall,
        context: trogonai_harness_wasmtime_host::HostToolCallContext,
    ) -> futures_util::future::BoxFuture<
        '_,
        Result<core::trogonstack::trogonai::host_tools::ToolResult, core::trogonstack::trogonai::host_tools::ToolError>,
    > {
        self.calls.lock().expect("file tool calls").push(request.name.clone());
        self.native.call_tool_admitted(request, context)
    }
    fn requires_mutation_resource(&self, name: &str) -> bool {
        self.native.requires_mutation_resource(name)
    }
    fn component_mutation_workspace(
        &self,
        request: &core::trogonstack::trogonai::host_tools::ToolCall,
    ) -> Result<
        trogonai_harness_wasmtime_host::host_mutations::MutationWorkspace,
        core::trogonstack::trogonai::host_tools::ToolError,
    > {
        self.native.component_mutation_workspace(request)
    }
}

struct FileSearchFixture(ExclusiveWorkspace);
impl FileSearchFixture {
    fn new() -> anyhow::Result<Self> {
        let fixture = Self(temp_workspace());
        let root = &fixture.0;
        std::fs::write(root.join("control.txt"), "TROGONAI_COMPONENT_FILE_CONTROL\n")?;
        std::fs::write(root.join("search-secret.txt"), "TROGONAI_COMPONENT_SEARCH_SECRET\n")?;
        Ok(fixture)
    }
    async fn state(&self, calls: Arc<Mutex<Vec<String>>>, backend: Arc<ScenarioBackend>) -> HostState {
        let root = self.0.to_str().expect("UTF-8 fixture root");
        let options = NativeCapabilityOptions::default()
            .with_workspace_info(core::trogonstack::trogonai::workspace::WorkspaceInfo {
                root: root.to_owned(),
                cwd: root.to_owned(),
                home: "/home/trogonai".to_owned(),
                git_available: false,
                ephemeral: true,
                permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
            })
            .with_tool_roles(
                support::file_tool_roles(std::path::Path::new(root))
                    .await
                    .expect("file tool components"),
            );
        HostState::with_policy(FileSearchNativePolicy {
            native: trogonai_harness_wasmtime_host::NativeHostPolicy::new(options),
            calls,
        })
        .with_available_capabilities([
            trogonai_harness_wasmtime_host::Capability::ConfigStore,
            trogonai_harness_wasmtime_host::Capability::PromptHistory,
            trogonai_harness_wasmtime_host::Capability::SessionStore,
            trogonai_harness_wasmtime_host::Capability::ResultStore,
            trogonai_harness_wasmtime_host::Capability::ToolCatalog,
            trogonai_harness_wasmtime_host::Capability::ToolCall,
            trogonai_harness_wasmtime_host::Capability::WorkspaceInfo,
        ])
        .with_store_scope(StoreScope::isolated(WorkspaceRoot::new(root).expect("root")))
        .with_provider_service(provider_service(backend))
    }
    fn assert_unchanged(&self) -> anyhow::Result<()> {
        assert_eq!(
            std::fs::read(self.0.join("control.txt"))?,
            b"TROGONAI_COMPONENT_FILE_CONTROL\n"
        );
        assert_eq!(
            std::fs::read(self.0.join("search-secret.txt"))?,
            b"TROGONAI_COMPONENT_SEARCH_SECRET\n"
        );
        Ok(())
    }
}
impl Drop for FileSearchFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn assert_component_search_refusals(backend: &ScenarioBackend, calls: &Mutex<Vec<String>>) {
    let requests = backend.requests.lock().expect("provider requests");
    let inventory: Vec<_> = requests
        .iter()
        .map(|request| {
            serde_json::json!({
                "tools": request.tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
                "selected_dynamic": request.selected_dynamic.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
            })
        })
        .collect();
    assert!(
        requests.iter().all(|request| request
            .tools
            .iter()
            .all(|tool| !matches!(tool.name.as_str(), "grep_files" | "glob_files"))
            && request
                .selected_dynamic
                .iter()
                .all(|tool| !matches!(tool.name.as_str(), "grep_files" | "glob_files"))),
        "{inventory:?}"
    );
    let final_messages = &requests.last().expect("final model request").messages;
    let deferred: Vec<_> = final_messages
        .iter()
        .filter_map(|message| match message {
            ProviderMessage::ToolResult {
                tool_call_id,
                tool_name,
                content,
                status,
                ..
            } if tool_name.as_str() == "read_file" && !content.contains("TROGONAI_COMPONENT_FILE_CONTROL") => {
                Some((tool_call_id, content, status))
            }
            _ => None,
        })
        .collect();
    assert!(
        deferred.len() <= 1,
        "only initial scoped instructions may defer the control: {deferred:?}"
    );
    for (id, content, status) in &deferred {
        assert!(id.as_str().starts_with("file-control-"), "{deferred:?}");
        assert_eq!(
            content.as_str(),
            trogonai_harness_types::ToolDeferral::ContextChanged.output(),
            "{deferred:?}"
        );
        assert_eq!(**status, trogonai_harness_types::ToolStatus::Error, "{deferred:?}");
    }
    assert_eq!(
        requests.len(),
        4 + deferred.len(),
        "one request per control, correlated deferral, refusal and completion"
    );
    let controls: Vec<_> = final_messages
        .iter()
        .filter_map(|message| match message {
            ProviderMessage::ToolResult {
                tool_call_id,
                tool_name,
                content,
                status,
                ..
            } if tool_name.as_str() == "read_file" && content.contains("TROGONAI_COMPONENT_FILE_CONTROL") => {
                Some((tool_call_id, status))
            }
            _ => None,
        })
        .collect();
    assert_eq!(controls.len(), 1, "the model receives the actual native read once");
    assert_eq!(*controls[0].1, trogonai_harness_types::ToolStatus::Success);
    for (id, name) in [("unsupported-grep", "grep_files"), ("unsupported-glob", "glob_files")] {
        let results: Vec<_> = final_messages
            .iter()
            .filter_map(|message| match message {
                ProviderMessage::ToolResult {
                    tool_call_id,
                    tool_name,
                    content,
                    status,
                    ..
                } if tool_call_id.as_str() == id && tool_name.as_str() == name => Some((content, status)),
                _ => None,
            })
            .collect();
        assert_eq!(
            results.len(),
            1,
            "the exact unavailable call gets one model-visible refusal"
        );
        assert_eq!(*results[0].1, trogonai_harness_types::ToolStatus::Error, "{results:?}");
        assert!(
            results[0].0.contains(&format!("Unsupported tool: {name}")),
            "{results:?}"
        );
        assert!(
            !results[0].0.contains("TROGONAI_COMPONENT_SEARCH_SECRET"),
            "{results:?}"
        );
    }
    assert_eq!(*calls.lock().expect("native calls"), vec!["read_file".to_owned()]);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn file_search_built_core_records_absent_search_with_an_approved_native_read() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let PreparedCoreComponent { engine, component } = PreparedCoreComponent::from_file(&path)?;
    let fixture = FileSearchFixture::new()?;
    let backend = Arc::new(ScenarioBackend::with_scenario(Scenario::FileReadThenUnsupportedSearch));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let stderr = MemoryOutputPipe::new(128 * 1024);
    let mut state = fixture.state(calls.clone(), backend.clone()).await;
    *wasmtime_wasi::WasiView::ctx(&mut state).ctx = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TROGONAI_AGENT_MAX_AGENT_STEPS", "6")
        .stdin(input)
        .stdout(output.clone())
        .stderr(stderr.clone())
        .build();
    let run = async {
        let mut store = store(&engine, state);
        let linker = core_linker(&engine)?;
        let instance = core::Core::instantiate_async(&mut store, &component, &linker).await?;
        let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
        store
            .run_concurrent(async |accessor| {
                lifecycle
                    .call_initialize(
                        accessor,
                        core::exports::trogonstack::trogonai::core_lifecycle::Initialization {
                            configuration: Some(br#"{"defaultModel":"openai/gpt-5"}"#.to_vec()),
                        },
                    )
                    .await
            })
            .await??
            .map_err(|error| anyhow::anyhow!("initialize: {error:?}"))?;
        store
            .run_concurrent(async |accessor| lifecycle.call_run(accessor).await)
            .await??
            .map_err(|error| anyhow::anyhow!("run: {error:?}"))?;
        store
            .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
            .await??
            .map_err(|error| anyhow::anyhow!("shutdown: {error:?}"))?;
        parse_output(&output)
    };
    let guard = CloseQueuedInputOnDrop(control.clone());
    let client = async {
        let _guard = guard;
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        );
        wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
        let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
        let session = response(&frames, "new")["result"]["sessionId"]
            .as_str()
            .expect("session id");
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"mode","method":"session/set_mode","params":{"sessionId":session,"modeId":"ask"}}));
        wait_for_output(&output, |frames| has_response(frames, "mode")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":"Read the approved control, then request the unavailable file searches."}]}}));
        let mut answered = Vec::new();
        tokio::time::timeout(support::HANG_GUARD, async {
            loop {
                let frames = parse_output(&output)?;
                let pending: Vec<_> = frames.iter().filter(|frame| frame["method"] == "session/request_permission" && !answered.contains(&frame["id"])).cloned().collect();
                for permission in pending {
                    let call = permission["params"]["toolCall"]["toolCallId"].as_str().expect("call id");
                    assert!(call.starts_with("file-control-"), "search must refuse before any approval: {permission}");
                    assert!(calls.lock().expect("native calls").is_empty(), "the native read must wait for approval");
                    let option = permission["params"]["options"].as_array().and_then(|choices| choices.iter().find(|choice| choice["kind"] == "allow_once")).and_then(|choice| choice["optionId"].as_str()).expect("allow_once");
                    control.send(serde_json::json!({"jsonrpc":"2.0","id":permission["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}));
                    answered.push(permission["id"].clone());
                }
                if has_response(&frames, "prompt") { break Ok::<_, anyhow::Error>(()); }
                control.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.map_err(|_| anyhow::anyhow!("file-search scope prompt did not settle"))??;
        assert_eq!(answered.len(), 1, "the imported read is approved once");
        Ok::<_, anyhow::Error>(())
    };
    let (run, client) = tokio::time::timeout(support::HANG_GUARD, async { tokio::join!(run, client) })
        .await
        .map_err(|_| anyhow::anyhow!("core file-search lifecycle did not settle"))?;
    client?;
    let frames = run?;
    assert!(
        response(&frames, "prompt").get("error").is_none(),
        "{frames:?}; {:?}",
        stderr.contents()
    );
    assert_component_search_refusals(&backend, &calls);
    fixture.assert_unchanged()?;
    Ok(())
}

struct FileSearchForward(
    tokio::sync::mpsc::UnboundedSender<
        trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::SessionEvent,
    >,
);

impl wasmtime::component::StreamConsumer<HostState> for FileSearchForward {
    type Item = trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::SessionEvent;

    fn poll_consume(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        store: wasmtime::StoreContextMut<HostState>,
        mut source: wasmtime::component::Source<'_, Self::Item>,
        _finish: bool,
    ) -> std::task::Poll<wasmtime::Result<wasmtime::component::StreamResult>> {
        let mut buffer = Vec::with_capacity(64);
        source.read(store, &mut buffer)?;
        for event in buffer {
            if self.0.send(event).is_err() {
                return std::task::Poll::Ready(Ok(wasmtime::component::StreamResult::Dropped));
            }
        }
        std::task::Poll::Ready(Ok(wasmtime::component::StreamResult::Completed))
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn file_search_built_embed_records_absent_search_with_an_approved_native_read() -> anyhow::Result<()> {
    let path = required_component("trogonai-embed.wasm");
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let fixture = FileSearchFixture::new()?;
    let backend = Arc::new(ScenarioBackend::with_scenario(Scenario::FileReadThenUnsupportedSearch));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let state = fixture.state(calls.clone(), backend.clone()).await;
    tokio::time::timeout(support::HANG_GUARD, async {
        let mut store = store(&engine, state);
        let linker = trogonai_harness_wasmtime_host::embed_linker(&engine)?;
        let instance =
            trogonai_harness_wasmtime_host::embed::Embed::instantiate_async(&mut store, &component, &linker).await?;
        let agent = instance.trogonstack_trogonai_agent();
        let session = store
            .run_concurrent(async |accessor| {
                agent
                    .call_open(accessor, Some(br#"{"defaultModel":"openai/gpt-5"}"#.to_vec()))
                    .await
            })
            .await??
            .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
        let receipt = store
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_prompt(
                        accessor,
                        session,
                        "file-search-turn".to_owned(),
                        "Read the approved control, then request the unavailable file searches.".to_owned(),
                        Vec::new(),
                    )
                    .await
            })
            .await??;
        assert_eq!(receipt.disposition, Disposition::Pending);
        let stream = store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        stream.pipe(&mut store, FileSearchForward(send))?;
        let events = tokio::time::timeout(
            support::HANG_GUARD,
            store.run_concurrent(async |accessor| {
                let mut events = Vec::new();
                let mut answered = false;
                while let Some(event) = receive.recv().await {
                    if let Observation::PermissionRequested(permission) = &event.event {
                        assert!(!answered, "only the imported control read may ask: {permission:?}");
                        assert!(permission.call_id.starts_with("file-control-"), "{permission:?}");
                        assert_eq!(permission.tool_name, "read_file");
                        assert!(
                            calls.lock().expect("native calls").is_empty(),
                            "the native read must wait for approval"
                        );
                        answered = true;
                        let receipt = agent
                            .session()
                            .call_respond_permission(
                                accessor,
                                session,
                                "allow-file-control".to_owned(),
                                permission.request_id,
                                PermissionChoice::AllowOnce,
                            )
                            .await?;
                        assert_eq!(receipt.disposition, Disposition::Accepted);
                    }
                    events.push(event);
                }
                assert!(answered, "the real native read requires approval: {events:?}");
                Ok::<_, anyhow::Error>(events)
            }),
        )
        .await
        .map_err(|_| anyhow::anyhow!("embedding file-search prompt did not settle"))???;
        assert!(
            matches!(
                events.last().map(|event| &event.event),
                Some(Observation::TurnFinished(TurnOutcome::Completed))
            ),
            "{events:?}"
        );
        session.resource_drop_async(&mut store).await?;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("embedding file-search lifecycle did not settle"))??;
    assert_component_search_refusals(&backend, &calls);
    // Auto mode puts the read to the reviewer before it asks the person.
    let reviews = backend.reviews.lock().expect("captured reviews");
    assert!(!reviews.is_empty(), "the approved read was never reviewed");
    for review in reviews.iter() {
        let asked: Vec<_> = reviewed_calls(review)
            .into_iter()
            .map(|call| (call.name.as_str(), call.id.as_str().starts_with("file-control-")))
            .collect();
        assert_eq!(asked, [("read_file", true)], "{review:?}");
    }
    drop(reviews);
    fixture.assert_unchanged()?;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_matches_native_instruction_text_and_later_targets() -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let root = temp_workspace();
    let root_text = root.to_str().expect("UTF-8 temp path").to_owned();
    let files = MemoryFileSystem::new()
        .with_file(
            "/home/trogonai/.trogonai-agent/AGENTS.md",
            "Always sign your commits.\n",
        )
        .with_file(format!("{root_text}/AGENTS.md"), "Workspace rule.\n")
        .with_file(format!("{root_text}/src/AGENTS.md"), "Source rule.\n")
        .with_directory(format!("{root_text}/src"));
    let native = instruction_provider(files.clone());
    let initial = native
        .gather_structured(&InitialContextInput {
            turn: trogonai_harness_agent::context_contract::ContextTurnId::from_parts("native", "1"),
            workspace_root: &root,
            access_scope: None,
            targets: &[],
            omissions: &[],
            omission_summary: None,
            context_limits: &trogonai_harness_config::Limits::default(),
            bounded_reconstruction: false,
        })
        .await;
    let initial_text = initial.context.content.as_deref().expect("native workspace rules");
    assert!(initial_text.contains("Workspace rule."), "{initial_text}");
    assert!(!initial_text.contains("Source rule."), "{initial_text}");

    let backend = Arc::new(ScenarioBackend::with_scenario(Scenario::WriteFile));
    let provider = provider_service(backend.clone());
    let stores = HostStores::in_memory();
    let scope = StoreScope::isolated(WorkspaceRoot::new(&root_text).expect("workspace"));
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let run = run_instructed_core(
        &path,
        stores,
        scope,
        provider,
        InstructedWorkspace {
            context: instruction_provider(files),
            root: &root_text,
        },
        input,
        output.clone(),
    );
    let client = async {
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        );
        wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
        let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
        let session_id = response(&frames, "new")["result"]["sessionId"]
            .as_str()
            .expect("session id");
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"mode","method":"session/set_mode","params":{"sessionId":session_id,"modeId":"ask"}}));
        wait_for_output(&output, |frames| has_response(frames, "mode")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session_id,"prompt":[{"type":"text","text":"edit src"}]}}));
        tokio::time::timeout(support::HANG_GUARD, async {
            let mut answered: Vec<serde_json::Value> = Vec::new();
            loop {
                if let Ok(frames) = parse_output(&output) {
                    let pending: Vec<serde_json::Value> = frames
                        .iter()
                        .filter(|frame| frame["method"] == "session/request_permission")
                        .map(|frame| frame["id"].clone())
                        .filter(|id| !answered.contains(id))
                        .collect();
                    for id in pending {
                        control.send(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "outcome": {
                                    "outcome": "selected",
                                    "optionId": "allow_once"
                                }
                            }
                        }));
                        answered.push(id);
                    }
                }
                if backend.stream_calls.load(Ordering::SeqCst) >= 3
                    && parse_output(&output).is_ok_and(|frames| has_response(&frames, "prompt"))
                {
                    return;
                }
                control.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "instruction turn did not reach a second model request; frames={:?}; requests={}",
                parse_output(&output),
                backend.stream_calls.load(Ordering::SeqCst)
            )
        })?;
        control.close();
        Ok::<(), anyhow::Error>(())
    };
    let (run, client) = tokio::join!(run, client);
    client?;
    let (frames, stderr) = run?;
    let requests = backend.requests.lock().expect("captured requests");
    assert!(
        requests.len() >= 3,
        "requests={} frames={frames:?} stderr={stderr}",
        requests.len()
    );
    let first = request_text(&requests[0]);
    let second = request_text(&requests[1]);
    let third = request_text(&requests[2]);
    assert!(
        first.contains(initial_text),
        "first request missing native instructions\n{first}\nstderr={stderr}"
    );
    assert!(
        !first.contains("Source rule."),
        "initial gather included a nested rule\n{first}"
    );
    assert!(
        second.contains("Source rule."),
        "later selection did not reach the model\n{second}\nframes={frames:?}\nstderr={stderr}"
    );
    assert!(
        second.contains("Scoped project instructions were added before execution."),
        "the write ran before the nested rule was shown\n{second}"
    );
    assert!(
        third.contains("wrote "),
        "the reissued write did not run through the host\n{third}\nframes={frames:?}\nstderr={stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/lib.rs"))?,
        "fn main() {}",
        "frames={frames:?} stderr={stderr}"
    );
    std::fs::remove_dir_all(&root)?;
    Ok(())
}

/// A workspace directory this process created exclusively.
///
/// `create_dir_all` on a path named only by pid and `SystemTime` reuses a
/// directory when two tests sample the same clock tick. The retained-mutation
/// cases then share `.git/config`, so a cancel observes another case's write.
struct ExclusiveWorkspace {
    path: PathBuf,
}

impl ExclusiveWorkspace {
    fn create() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let base = support::temp_dir().join(format!("trogonai-acp-component-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("temp workspace parent");
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        loop {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time moves forward")
                .as_nanos();
            let path = base.join(format!("{sequence}-{nanos}"));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    std::fs::create_dir(path.join("src")).expect("temp workspace src");
                    return Self { path };
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("temp workspace: {error}"),
            }
        }
    }
}

impl AsRef<Path> for ExclusiveWorkspace {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl std::ops::Deref for ExclusiveWorkspace {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl Drop for ExclusiveWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn temp_workspace() -> ExclusiveWorkspace {
    ExclusiveWorkspace::create()
}

#[test]
fn concurrent_temp_workspaces_are_distinct_directories() {
    let mut handles = Vec::new();
    for _ in 0..32 {
        handles.push(std::thread::spawn(temp_workspace));
    }
    let workspaces: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("workspace thread"))
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    for workspace in &workspaces {
        assert!(
            seen.insert(workspace.to_path_buf()),
            "two cases allocated {}",
            workspace.display()
        );
        assert!(workspace.join("src").is_dir(), "{}", workspace.display());
        assert!(
            std::fs::create_dir(workspace.as_ref()).is_err(),
            "the allocator must not return a path it did not create exclusively: {}",
            workspace.display()
        );
    }
}

fn instruction_provider(files: MemoryFileSystem) -> Arc<DefaultContextProvider> {
    let environment: Arc<dyn Environment> = Arc::new(MapEnvironment::default());
    Arc::new(DefaultContextProvider::new(
        Arc::new(memory_host(files)),
        environment,
        Arc::new(Tracer::disabled()),
        TargetOs::Other,
        Some("/home/trogonai".to_owned()),
    ))
}

fn request_text(request: &ProviderRequest) -> String {
    request
        .messages
        .iter()
        .filter_map(trogonai_harness_types::chat::Message::content)
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn run_core_queued(
    path: &Path,
    stores: HostStores,
    scope: StoreScope,
    provider: Arc<HostProviderService>,
    workspace_root: &str,
    file_tools: bool,
    input: QueuedInput,
    output: MemoryOutputPipe,
) -> anyhow::Result<(Vec<serde_json::Value>, String)> {
    let workspace = core::trogonstack::trogonai::workspace::WorkspaceInfo {
        root: workspace_root.to_owned(),
        cwd: workspace_root.to_owned(),
        home: "/home/trogonai".to_owned(),
        git_available: false,
        ephemeral: true,
        permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
    };
    let mut capabilities = NativeCapabilityOptions::default().with_workspace_info(workspace);
    if file_tools {
        capabilities =
            capabilities.with_tool_roles(support::file_tool_roles(std::path::Path::new(workspace_root)).await?);
    }
    let prepared = PreparedCoreComponent::from_file(path)?;
    run_core_queued_with_capabilities(
        prepared,
        stores,
        scope,
        provider,
        CoreRunOptions {
            capabilities,
            max_steps: "1",
            definitions: None,
            policies: None,
        },
        input,
        output,
    )
    .await
}

struct CoreRunOptions<'a> {
    capabilities: NativeCapabilityOptions,
    max_steps: &'a str,
    /// The directory the host serves the agent definition from; `None` serves
    /// none, so the guest runs its built-in one.
    definitions: Option<&'a Path>,
    policies: Option<(HostLifecycleHooks, ModelCallComponent)>,
}

struct PreparedCoreComponent {
    engine: wasmtime::Engine,
    component: Component,
}

impl PreparedCoreComponent {
    fn from_file(path: &Path) -> anyhow::Result<Self> {
        let engine = engine()?;
        let component = Component::from_file(&engine, path)?;
        Ok(Self { engine, component })
    }
}

async fn run_core_queued_with_capabilities(
    prepared: PreparedCoreComponent,
    stores: HostStores,
    scope: StoreScope,
    provider: Arc<HostProviderService>,
    options: CoreRunOptions<'_>,
    input: QueuedInput,
    output: MemoryOutputPipe,
) -> anyhow::Result<(Vec<serde_json::Value>, String)> {
    let stderr = MemoryOutputPipe::new(128 * 1024);
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TROGONAI_AGENT_MAX_AGENT_STEPS", options.max_steps)
        .stdin(input)
        .stdout(output.clone())
        .stderr(stderr.clone())
        .build();
    let mut state = HostState::native_with_wasi(stores, options.capabilities, wasi)
        .with_store_scope(scope)
        .with_provider_service(provider);
    if let Some((hooks, plugin)) = options.policies {
        state = state.with_lifecycle_hooks(hooks).with_model_call_component(plugin);
    }
    if let Some(directory) = options.definitions {
        state = state.with_definitions(Arc::new(DirectoryDefinitions::new(directory)));
    }
    let PreparedCoreComponent { engine, component } = prepared;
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
    store
        .run_concurrent(async |accessor| lifecycle.call_run(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core run failed: {error:?}"))?;
    store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core shutdown failed: {error:?}"))?;
    Ok((
        parse_output(&output)?,
        String::from_utf8_lossy(&stderr.contents()).into_owned(),
    ))
}

/// The workspace an instructed core run gathers context from and writes into.
struct InstructedWorkspace<'a> {
    context: Arc<DefaultContextProvider>,
    root: &'a str,
}

async fn run_instructed_core(
    path: &Path,
    stores: HostStores,
    scope: StoreScope,
    provider: Arc<HostProviderService>,
    workspace: InstructedWorkspace<'_>,
    input: QueuedInput,
    output: MemoryOutputPipe,
) -> anyhow::Result<(Vec<serde_json::Value>, String)> {
    let InstructedWorkspace {
        context,
        root: workspace_root,
    } = workspace;
    let stderr = MemoryOutputPipe::new(128 * 1024);
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .env("TROGONAI_AGENT_MAX_AGENT_STEPS", "4")
        .stdin(input)
        .stdout(output.clone())
        .stderr(stderr.clone())
        .build();
    let workspace = core::trogonstack::trogonai::workspace::WorkspaceInfo {
        root: workspace_root.to_owned(),
        cwd: workspace_root.to_owned(),
        home: "/home/trogonai".to_owned(),
        git_available: false,
        ephemeral: true,
        permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
    };
    let capabilities = NativeCapabilityOptions::default()
        .with_workspace_info(workspace.clone())
        .with_tool_roles(support::file_tool_roles(std::path::Path::new(workspace_root)).await?);
    let context_host = Arc::new(memory_host(MemoryFileSystem::new().with_directory(workspace_root)));
    let environment: Arc<dyn Environment> = Arc::new(MapEnvironment::default());
    let state = HostState::native_with_wasi(stores, capabilities, wasi)
        .with_store_scope(scope)
        .with_context_service(
            context,
            PathBuf::from(workspace_root),
            workspace,
            context_host,
            environment,
        )
        .with_provider_service(provider);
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
    store
        .run_concurrent(async |accessor| lifecycle.call_run(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core run failed: {error:?}"))?;
    store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core shutdown failed: {error:?}"))?;
    Ok((
        parse_output(&output)?,
        String::from_utf8_lossy(&stderr.contents()).into_owned(),
    ))
}

fn parse_output(output: &MemoryOutputPipe) -> anyhow::Result<Vec<serde_json::Value>> {
    let output = output.contents();
    assert!(!output.windows(HOST_SECRET.len()).any(|window| window == HOST_SECRET));
    Ok(std::str::from_utf8(&output)?
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?)
}

async fn wait_for_output(
    output: &MemoryOutputPipe,
    ready: impl Fn(&[serde_json::Value]) -> bool,
) -> anyhow::Result<Vec<serde_json::Value>> {
    tokio::time::timeout(support::HANG_GUARD, async {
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

/// Initializes, opens a session, sends `text` as one prompt, waits for its
/// response, and closes the input.
async fn prompt_once(control: &QueuedInputControl, output: &MemoryOutputPipe, text: &str) -> anyhow::Result<()> {
    // Closes the input on every way out, so a failed wait ends the guest
    // instead of leaving it waiting for more input.
    let _close = CloseQueuedInputOnDrop(control.clone());
    control.send(
        serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
    );
    wait_for_output(output, |frames| has_response(frames, "initialize")).await?;
    control.send(serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
    let frames = wait_for_output(output, |frames| has_response(frames, "new")).await?;
    let session_id = response(&frames, "new")["result"]["sessionId"]
        .as_str()
        .expect("session id");
    control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session_id,"prompt":[{"type":"text","text":text}]}}));
    drive_until_output(control, output, |frames| has_response(frames, "prompt")).await?;
    Ok(())
}

async fn drive_until_output(
    input: &QueuedInputControl,
    output: &MemoryOutputPipe,
    ready: impl Fn(&[serde_json::Value]) -> bool,
) -> anyhow::Result<Vec<serde_json::Value>> {
    tokio::time::timeout(support::HANG_GUARD, async {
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

#[derive(Clone, Default)]
struct QueuedInput {
    state: Arc<QueuedInputState>,
}

impl QueuedInput {
    fn control(&self) -> QueuedInputControl {
        QueuedInputControl {
            state: Arc::clone(&self.state),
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
            state: Arc::clone(&self.state),
        })
    }
}

#[derive(Clone)]
struct QueuedInputControl {
    state: Arc<QueuedInputState>,
}

impl QueuedInputControl {
    fn send(&self, frame: serde_json::Value) {
        self.send_bytes(format!("{frame}\n").as_bytes());
    }

    fn send_bytes(&self, fragment: &[u8]) {
        let mut bytes = self.state.bytes.lock().expect("input queue");
        bytes.extend(fragment);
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
                let chunk = bytes.drain(..count).collect::<Vec<_>>();
                buffer.put_slice(&chunk);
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

fn response<'a>(frames: &'a [serde_json::Value], id: &str) -> &'a serde_json::Value {
    frames
        .iter()
        .find(|frame| frame["id"] == id)
        .unwrap_or_else(|| panic!("response {id:?} missing from {frames:?}"))
}

const HOST_SECRET: &[u8] = b"host-owned-rust-fixture-key";

fn provider_service(backend: Arc<ScenarioBackend>) -> Arc<HostProviderService> {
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

struct ScenarioBackend {
    credential: Credential,
    scenario: Scenario,
    requests: Mutex<Vec<ProviderRequest>>,
    /// Automatic permission reviews, kept apart from the turns the scenario
    /// scripts so they neither count as turns nor steer the script.
    reviews: Mutex<Vec<ProviderRequest>>,
    models_calls: AtomicUsize,
    stream_calls: AtomicUsize,
}

impl ScenarioBackend {
    fn new() -> Self {
        Self::with_scenario(Scenario::Completion)
    }

    fn with_scenario(scenario: Scenario) -> Self {
        Self {
            credential: Credential::new(std::str::from_utf8(HOST_SECRET).expect("secret")).expect("credential"),
            scenario,
            requests: Mutex::new(Vec::new()),
            reviews: Mutex::new(Vec::new()),
            models_calls: AtomicUsize::new(0),
            stream_calls: AtomicUsize::new(0),
        }
    }
}

#[derive(Clone, Copy)]
enum Scenario {
    Completion,
    MidstreamFailure,
    Pending,
    WriteFile,
    WorkspaceThenUnsupportedShell,
    FileReadThenUnsupportedSearch,
}

#[async_trait]
impl HostProviderBackend for ScenarioBackend {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.models_calls.fetch_add(1, Ordering::SeqCst);
        Ok(["openai/gpt-5", "test/alternate"]
            .into_iter()
            .map(|model| ModelId::new(model).expect("model"))
            .collect())
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        assert_eq!(self.credential.expose(), "host-owned-rust-fixture-key");
        if is_review(&request) {
            self.reviews.lock().expect("captured reviews").push(request);
            admission
                .admit()
                .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
            return Ok(cautious_verdict());
        }
        self.stream_calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().expect("captured requests").push(request);
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        match self.scenario {
            Scenario::Completion => Ok(Box::pin(stream::iter([
                Ok(StreamEvent::Content("host completion".to_owned())),
                Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                    content: Some("host completion".to_owned()),
                    finish_reason: Some(FinishReason::Stop),
                    usage: ProviderUsage {
                        input_tokens: Some(7),
                        output_tokens: Some(3),
                        ..ProviderUsage::default()
                    },
                    ..ProviderCompletion::default()
                }))),
            ]))),
            Scenario::MidstreamFailure => Ok(Box::pin(stream::iter([
                Ok(StreamEvent::Content("partial".to_owned())),
                Err(ProviderError::Upstream {
                    status: 502,
                    message: "host stream failed".to_owned(),
                }),
            ]))),
            Scenario::Pending => Ok(Box::pin(stream::pending())),
            Scenario::WorkspaceThenUnsupportedShell => {
                let requests = self.requests.lock().expect("captured requests");
                let messages = &requests.last().expect("the admitted request").messages;
                let controlled = messages.iter().any(|message| {
                    matches!(
                        message,
                        ProviderMessage::ToolResult { tool_name, content, .. }
                            if tool_name.as_str() == "workspace_execute"
                                && content.contains("TROGONAI_COMPONENT_WORKSPACE_CONTROL")
                    )
                });
                let refused = messages.iter().any(|message| {
                    matches!(
                        message,
                        ProviderMessage::ToolResult { tool_call_id, .. }
                            if tool_call_id.as_str() == "unsupported-shell"
                    )
                });
                if refused {
                    return Ok(Box::pin(stream::iter([
                        Ok(StreamEvent::Content("unsupported shell refused".to_owned())),
                        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                            content: Some("unsupported shell refused".to_owned()),
                            finish_reason: Some(FinishReason::Stop),
                            ..ProviderCompletion::default()
                        }))),
                    ])));
                }
                let call = if controlled {
                    ToolCall::local(
                        ToolCallId::new("unsupported-shell").expect("call id"),
                        ToolName::new("shell_session").expect("tool"),
                        r#"{"action":"run","tty":true,"profile":"clean","yield_time_ms":0,"command":"printf must-not-execute"}"#.to_owned(),
                    )
                } else {
                    ToolCall::local(
                        ToolCallId::new(format!(
                            "workspace-control-{}",
                            self.stream_calls.load(Ordering::SeqCst)
                        ))
                        .expect("call id"),
                        ToolName::new("workspace_execute").expect("tool"),
                        r#"{"command":"true"}"#.to_owned(),
                    )
                };
                let id = call.id.clone();
                let name = call.name.clone();
                Ok(Box::pin(stream::iter([
                    Ok(StreamEvent::ToolCallStarted { id, name }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![call],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ])))
            }

            Scenario::FileReadThenUnsupportedSearch => {
                let requests = self.requests.lock().expect("captured requests");
                let messages = &requests.last().expect("admitted request").messages;
                let has = |id: &str| {
                    messages.iter().any(|message| matches!(message, ProviderMessage::ToolResult { tool_call_id, .. } if tool_call_id.as_str() == id))
                };
                let controlled = messages.iter().any(|message| matches!(message, ProviderMessage::ToolResult { tool_name, content, .. } if tool_name.as_str() == "read_file" && content.contains("TROGONAI_COMPONENT_FILE_CONTROL")));
                let call = if !controlled {
                    Some(ToolCall::local(
                        ToolCallId::new(format!("file-control-{}", self.stream_calls.load(Ordering::SeqCst)))
                            .expect("call"),
                        ToolName::new("read_file").expect("name"),
                        r#"{"path":"control.txt"}"#.to_owned(),
                    ))
                } else if !has("unsupported-grep") {
                    Some(ToolCall::local(
                        ToolCallId::new("unsupported-grep").expect("call"),
                        ToolName::new("grep_files").expect("name"),
                        r#"{"pattern":"private","path":"search-secret.txt"}"#.to_owned(),
                    ))
                } else if !has("unsupported-glob") {
                    Some(ToolCall::local(
                        ToolCallId::new("unsupported-glob").expect("call"),
                        ToolName::new("glob_files").expect("name"),
                        r#"{"pattern":"search-secret*"}"#.to_owned(),
                    ))
                } else {
                    None
                };
                if let Some(call) = call {
                    let id = call.id.clone();
                    let name = call.name.clone();
                    Ok(Box::pin(stream::iter([
                        Ok(StreamEvent::ToolCallStarted { id, name }),
                        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                            tool_calls: vec![call],
                            finish_reason: Some(FinishReason::ToolCalls),
                            ..ProviderCompletion::default()
                        }))),
                    ])))
                } else {
                    Ok(Box::pin(stream::iter([
                        Ok(StreamEvent::Content("file searches unavailable".to_owned())),
                        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                            content: Some("file searches unavailable".to_owned()),
                            finish_reason: Some(FinishReason::Stop),
                            ..ProviderCompletion::default()
                        }))),
                    ])))
                }
            }
            Scenario::WriteFile => {
                // The first write is deferred so the nested rule can be shown;
                // the model then reissues it, and only that one is executed.
                let calls = self.stream_calls.load(Ordering::SeqCst);
                if calls <= 2 {
                    let call = ToolCall::local(
                        ToolCallId::new(format!("call-write-{calls}")).expect("call id"),
                        ToolName::new("write_file").expect("tool"),
                        r#"{"path":"src/lib.rs","content":"fn main() {}"}"#.to_owned(),
                    );
                    let id = call.id.clone();
                    let name = call.name.clone();
                    Ok(Box::pin(stream::iter([
                        Ok(StreamEvent::ToolCallStarted { id, name }),
                        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                            tool_calls: vec![call],
                            finish_reason: Some(FinishReason::ToolCalls),
                            ..ProviderCompletion::default()
                        }))),
                    ])))
                } else {
                    Ok(Box::pin(stream::iter([
                        Ok(StreamEvent::Content("wrote the file".to_owned())),
                        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                            content: Some("wrote the file".to_owned()),
                            finish_reason: Some(FinishReason::Stop),
                            ..ProviderCompletion::default()
                        }))),
                    ])))
                }
            }
        }
    }
}

struct ImageWorkspace(std::path::PathBuf);

impl ImageWorkspace {
    fn create() -> anyhow::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = support::temp_dir().join(format!(
            "trogonai-terminal-image-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
}

impl Drop for ImageWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ImageAnswering {
    answer_prefix: &'static str,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
}

#[async_trait]
impl HostProviderBackend for ImageAnswering {
    async fn model_catalog(&self) -> Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, ProviderError> {
        Ok(["rust/test1", "openai/gpt-5"]
            .into_iter()
            .map(|id| trogonai_harness_gateway::model_catalog::CatalogEntry {
                name: None,
                id: ModelId::new(id).unwrap(),
                model_type: "language".into(),
                released: 0,
                has_tool_use: false,
                has_reasoning: false,
                reasoning_efforts: vec![],
                supports_fast_mode: false,
                premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
                has_vision: true,
                has_file_input: false,
                has_web_search: false,
                has_explicit_caching: false,
                has_implicit_caching: false,
                context_window: 100000,
                max_tokens: 4096,
                web_search_price: None,
            })
            .collect())
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let mut requests = self.requests.lock().expect("provider requests");
        requests.push(request);
        let answer = format!("{} {}", self.answer_prefix, requests.len());
        Ok(Box::pin(stream::iter([
            Ok(StreamEvent::Content(answer)),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

#[path = "support/native_image_disk.rs"]
mod native_image_disk;

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_image_turn_reopens_native_disk() -> anyhow::Result<()> {
    image_turn_reopens_native_disk(false).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_image_turn_reopens_native_disk_through_core() -> anyhow::Result<()> {
    image_turn_reopens_native_disk(true).await
}

async fn image_turn_reopens_native_disk(typed: bool) -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let home = ImageWorkspace::create()?;
    let workspace = ImageWorkspace::create()?;
    let root = workspace.0.to_string_lossy().into_owned();
    let scope = StoreScope::isolated(WorkspaceRoot::new(&root).expect("workspace"));
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let bytes = trogonai_harness_text::base64::decode(png)?;
    let mut session = String::new();
    let mut original = Vec::new();
    for reopen in [false, true] {
        let backend = native_image_disk::backend(&home.0, &workspace.0).await?;
        if reopen {
            let saved = backend
                .session_load(&scope, session.clone())
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?
                .unwrap();
            let envelope: serde_json::Value = serde_json::from_slice(&saved.value)?;
            assert!(
                envelope["images"].as_object().unwrap().values().all(|v| v.is_string()),
                "typed={typed} envelope={envelope}"
            );
        }
        let weak_backend = Arc::downgrade(&backend);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = Arc::new(ImageAnswering {
            answer_prefix: "disk answer",
            requests: requests.clone(),
        });
        let weak_provider = Arc::downgrade(&provider);
        if typed && !reopen {
            let engine = engine()?;
            let component = Component::from_file(&engine, required_component("trogonai-embed.wasm"))?;
            let state = HostState::native(
                HostStores::in_memory().with_sessions(backend),
                NativeCapabilityOptions::default().with_workspace_info(
                    core::trogonstack::trogonai::workspace::WorkspaceInfo {
                        root: root.clone(),
                        cwd: root.clone(),
                        home: "/home/trogonai".into(),
                        git_available: false,
                        ephemeral: false,
                        permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
                    },
                ),
            );
            let mut guest = store(
                &engine,
                state
                    .with_store_scope(scope.new_session())
                    .with_provider_service(support::host_provider_service(provider)),
            );
            let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
            let agent = instance.trogonstack_trogonai_agent();
            let resource = guest
                .run_concurrent(async |a| {
                    agent
                        .call_open(a, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                        .await
                })
                .await??
                .map_err(|e| anyhow::anyhow!("open {e:?}"))?;
            session = guest
                .run_concurrent(async |a| agent.session().call_id(a, resource).await)
                .await??;
            guest
                .run_concurrent(async |a| {
                    agent
                        .session()
                        .call_prompt(
                            a,
                            resource,
                            "image".into(),
                            "describe PNG".into(),
                            vec![EmbeddedImage::Inline(InlineImage {
                                media_type: "image/png".into(),
                                bytes: bytes.clone(),
                            })],
                        )
                        .await
                })
                .await??;
            tokio::time::timeout(
                support::HANG_GUARD,
                guest.run_concurrent(async |a| {
                    loop {
                        let result = agent.session().call_command_status(a, resource, "image".into()).await?;
                        if result.disposition == Disposition::Accepted {
                            anyhow::ensure!(result.message.is_none(), "{result:?}");
                            break Ok::<_, anyhow::Error>(());
                        }
                        anyhow::ensure!(result.disposition == Disposition::Pending, "{result:?}");
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                }),
            )
            .await???;
            drop(guest);
            original = image_conversation(&requests.lock().unwrap()[0]);
            assert!(weak_backend.upgrade().is_none());
            assert!(weak_provider.upgrade().is_none());
            continue;
        }
        let input = QueuedInput::default();
        let control = input.control();
        let output = MemoryOutputPipe::new(512 * 1024);
        let guest_scope = scope.new_session();
        if reopen {
            guest_scope.admit_root(trogonai_harness_types::SessionId::new(&session)?)?;
        }
        let run = run_core_queued(
            &path,
            HostStores::in_memory().with_sessions(backend),
            guest_scope,
            support::host_provider_service(provider),
            &root,
            false,
            input,
            output.clone(),
        );
        let client = async {
            control.send(serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}));
            let initialized = wait_for_output(&output, |f| has_response(f, "initialize")).await?;
            assert_eq!(
                response(&initialized, "initialize")["result"]["agentCapabilities"]["promptCapabilities"]["image"],
                true
            );
            let method = if reopen { "session/load" } else { "session/new" };
            control
                .send(serde_json::json!({"jsonrpc":"2.0","id":"open","method":method,"params":{"sessionId":session}}));
            let frames = wait_for_output(&output, |f| has_response(f, "open")).await?;
            anyhow::ensure!(response(&frames, "open")["error"].is_null(), "open: {:?}", frames);
            if !reopen {
                session = response(&frames, "open")["result"]["sessionId"]
                    .as_str()
                    .unwrap()
                    .to_owned();
            }
            let prompt = if reopen {
                serde_json::json!([{"type":"text","text":"after reopen"}])
            } else {
                serde_json::json!([{"type":"text","text":"describe PNG"},{"type":"image","mimeType":"image/png","data":png}])
            };
            control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session,"prompt":prompt}}));
            let frames = tokio::time::timeout(support::HANG_GUARD, async {
                loop {
                    let frames = parse_output(&output)?;
                    if has_response(&frames, "prompt") {
                        break Ok::<_, anyhow::Error>(frames);
                    }
                    control.send(serde_json::json!({"jsonrpc":"2.0","method":"test/tick"}));
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .map_err(|e| anyhow::anyhow!("{e}; frames={:?}", parse_output(&output)))??;
            anyhow::ensure!(response(&frames, "prompt")["error"].is_null(), "prompt: {:?}", frames);
            control.close();
            Ok::<_, anyhow::Error>(())
        };
        tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, client) }).await??;
        assert!(weak_backend.upgrade().is_none());
        assert!(weak_provider.upgrade().is_none());
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        let mut count = 0;
        for (position, message) in request.messages.iter().enumerate() {
            if let trogonai_harness_types::Message::User { images, .. } = message {
                for (attachment, snapshot) in images.iter().zip(request.images.for_message(position)) {
                    assert_eq!(snapshot.bytes(), bytes);
                    assert_eq!(snapshot.media_type(), "image/png");
                    assert_eq!(
                        attachment.snapshot_sha256.as_deref(),
                        Some(trogonai_harness_types::ContentHash::of(&bytes).to_string().as_str())
                    );
                    count += 1;
                }
            }
        }
        assert_eq!(count, 1, "typed={typed} reopen={reopen} request={request:?}");
        let actual = image_conversation(request);
        if reopen {
            let mut expected = original.clone();
            expected.push(trogonai_harness_types::Message::assistant(
                Some("disk answer 1".into()),
                Vec::new(),
            ));
            expected.push(trogonai_harness_types::Message::user("after reopen"));
            assert_eq!(actual, expected);
        } else {
            original = actual;
        }
        let text = format!("{:?}", request.messages);
        assert!(text.contains("describe PNG"));
        if reopen {
            assert!(text.contains("disk answer 1"));
            assert!(text.contains("after reopen"));
        }
    }
    Ok(())
}

fn image_conversation(request: &ProviderRequest) -> Vec<trogonai_harness_types::Message> {
    request
        .messages
        .iter()
        .filter(|m| m.role() != trogonai_harness_types::Role::System)
        .cloned()
        .map(|mut message| {
            if let trogonai_harness_types::Message::User { content, images } = &mut message {
                *content = support::runtime_note::without_note(content).to_owned();
                for image in images {
                    image.snapshot_path = Some(format!(
                        "images/{}",
                        trogonai_harness_session::SnapshotLeaf::of(image).unwrap().as_str()
                    ));
                }
            }
            message
        })
        .collect()
}

#[path = "support/child_lifecycle_provider.rs"]
mod child_lifecycle_provider;

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_native_child_completes_before_parent_continuation() -> anyhow::Result<()> {
    core_native_child("plain").await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_native_child_response_preserves_a_partial_client_frame() -> anyhow::Result<()> {
    core_native_child_with_fragment("plain", true).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_native_sensitive_child_allow() -> anyhow::Result<()> {
    core_native_child("allow").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_native_sensitive_child_always() -> anyhow::Result<()> {
    core_native_child("always").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_native_sensitive_child_deny() -> anyhow::Result<()> {
    core_native_child("deny").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_native_sensitive_child_cancel() -> anyhow::Result<()> {
    core_native_child("cancel").await
}

async fn core_native_child(action: &str) -> anyhow::Result<()> {
    core_native_child_with_fragment(action, false).await
}

async fn core_native_child_with_fragment(action: &str, fragmented: bool) -> anyhow::Result<()> {
    let path = required_component("trogonai-core.wasm");
    let home = ImageWorkspace::create()?;
    let workspace = ImageWorkspace::create()?;
    let root = workspace.0.to_string_lossy().into_owned();
    let scope = StoreScope::isolated(WorkspaceRoot::new(&root).expect("workspace"));
    std::fs::write(workspace.0.join("approval-control"), "APPROVED_CHILD_READ")?;
    let backend = native_image_disk::backend(&home.0, &workspace.0).await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let capabilities = NativeCapabilityOptions::default()
        .with_tool_roles(support::file_tool_roles(std::path::Path::new(&root)).await?)
        .with_workspace_info(core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: root.clone(),
            cwd: root.clone(),
            home: "/home/trogonai".into(),
            git_available: false,
            ephemeral: false,
            permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        });
    let provider: Arc<dyn HostProviderBackend> = if action == "plain" {
        Arc::new(child_lifecycle_provider::ChildProvider(calls.clone()))
    } else {
        Arc::new(child_lifecycle_provider::SensitiveChildProvider {
            calls: calls.clone(),
            path: workspace.0.join("approval-control").to_string_lossy().into_owned(),
            deny: action == "deny",
        })
    };
    let stores = HostStores::in_memory().with_sessions(backend);
    let application = HostState::with_in_memory_stores(stores.clone())
        .with_store_scope(scope.clone())
        .application_client();
    let run = run_core_queued_with_capabilities(
        PreparedCoreComponent::from_file(&path)?,
        stores,
        scope,
        support::host_provider_service(provider),
        CoreRunOptions {
            capabilities,
            max_steps: "10",
            definitions: None,
            policies: None,
        },
        input,
        output.clone(),
    );
    let client = async {
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}),
        );
        wait_for_output(&output, |f| has_response(f, "initialize"))
            .await
            .map_err(|e| anyhow::anyhow!("initialize: {e}; frames={:?}", parse_output(&output)))?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
        let frames = wait_for_output(&output, |f| has_response(f, "new"))
            .await
            .map_err(|e| anyhow::anyhow!("new: {e}; frames={:?}", parse_output(&output)))?;
        let session = response(&frames, "new")["result"]["sessionId"]
            .as_str()
            .expect("native session")
            .to_owned();
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":"hello"}]}}));
        if fragmented {
            control.send_bytes(br#"{"jsonrpc":"2.0","id":"after-prompt","method":"session/set_mode","params":{"#);
        }
        let mut approvals = 0;
        let mut answered = Vec::new();
        let frames = tokio::time::timeout(support::HANG_GUARD, async {
            loop {
                let frames = parse_output(&output)?;
                for permission in frames.iter().filter(|f| f["method"] == "session/request_permission") {
                    if answered.contains(&permission["id"]) { continue; }
                    approvals += 1;
                    assert_ne!(action, "plain");
                    assert_eq!(approvals, 1);
                    assert_eq!(calls.load(Ordering::SeqCst), 2);
                    assert_eq!(permission["params"]["toolCall"]["toolCallId"], "child-sensitive-read");
                    answered.push(permission["id"].clone());
                    if action == "cancel" {
                        control.send(serde_json::json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}));
                    } else {
                        let offers = application.pending_approvals().await.map_err(|error| anyhow::anyhow!("host offers: {error:?}"))?;
                        anyhow::ensure!(offers.len() == 1, "one exact canonical child approval");
                        let answer = match action { "allow" => trogonai_harness_permissions::PromptAnswer::Once, "always" => trogonai_harness_permissions::PromptAnswer::Always, _ => trogonai_harness_permissions::PromptAnswer::Deny };
                        application.answer_approval(&offers[0], answer).await.map_err(|error| anyhow::anyhow!("host client answer: {error:?}"))?;
                        anyhow::ensure!(application.answer_approval(&offers[0], answer).await.is_err(), "approval offer is single use");
                        let kind = match action { "allow" => "allow_once", "always" => "allow_always", _ => "reject_once" };
                        let option = permission["params"]["options"].as_array().unwrap().iter().find(|c| c["kind"] == kind).expect("permission option")["optionId"].clone();
                        control.send(serde_json::json!({"jsonrpc":"2.0","id":permission["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}));
                    }
                }
                if has_response(&frames, "prompt") { break Ok::<_, anyhow::Error>(frames); }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.map_err(|e| anyhow::anyhow!("{e}; action={action}; approvals={approvals}; calls={}; frames={:?}", calls.load(Ordering::SeqCst), parse_output(&output)))??;
        assert_eq!(approvals, usize::from(action != "plain"));
        assert!(response(&frames, "prompt")["error"].is_null(), "{frames:?}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            if action == "plain" {
                3
            } else if action == "cancel" {
                2
            } else {
                4
            },
            "parent, child, parent continuation only"
        );
        if fragmented {
            control.send_bytes(format!("\"sessionId\":\"{session}\",\"modeId\":\"ask\"}}}}\n").as_bytes());
            let frames = wait_for_output(&output, |frames| has_response(frames, "after-prompt")).await?;
            assert!(response(&frames, "after-prompt")["error"].is_null(), "{frames:?}");
            assert_eq!(calls.load(Ordering::SeqCst), 3);
        }
        control.close();
        Ok::<_, anyhow::Error>(())
    };
    tokio::time::timeout(support::HANG_GUARD, async { tokio::try_join!(run, client) }).await??;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        if action == "plain" {
            3
        } else if action == "cancel" {
            2
        } else {
            4
        },
        "shutdown must not redeliver completion"
    );
    Ok(())
}

#[path = "support/retained_mutation.rs"]
mod retained_mutation;

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_retained_mutation_approval_commits_exact_preview() -> anyhow::Result<()> {
    retained_core_mutation("allow_once").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_retained_mutation_deny_has_no_effect() -> anyhow::Result<()> {
    retained_core_mutation("reject_once").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_retained_mutation_cancel_has_no_effect() -> anyhow::Result<()> {
    retained_core_mutation("cancel").await
}
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_retained_mutation_refuses_preimage_changed_during_approval() -> anyhow::Result<()> {
    retained_core_mutation("stale").await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_retained_mutation_always_retains_the_reviewed_grant() -> anyhow::Result<()> {
    retained_core_mutation("allow_always").await
}

async fn retained_core_mutation(action: &str) -> anyhow::Result<()> {
    let root = temp_workspace();
    std::fs::create_dir_all(root.join(".git"))?;
    std::fs::write(root.join(".git/config"), "original contents")?;
    let root_text = root.to_string_lossy().into_owned();
    let backend = retained_mutation::MutationProvider::shared(action == "allow_always");
    let input = QueuedInput::default();
    let control = input.control();
    let output = MemoryOutputPipe::new(512 * 1024);
    let workspace = core::trogonstack::trogonai::workspace::WorkspaceInfo {
        root: root_text.clone(),
        cwd: root_text.clone(),
        home: "/home/trogonai".into(),
        git_available: false,
        ephemeral: true,
        permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
    };
    let run = run_core_queued_with_capabilities(
        PreparedCoreComponent::from_file(&required_component("trogonai-core.wasm"))?,
        HostStores::in_memory(),
        StoreScope::isolated(WorkspaceRoot::new(&root_text).expect("absolute root")),
        support::host_provider_service(backend.clone()),
        CoreRunOptions {
            capabilities: NativeCapabilityOptions::default()
                .with_workspace_info(workspace)
                .with_tool_roles(support::file_tool_roles(std::path::Path::new(&root_text)).await?),
            max_steps: "3",
            definitions: None,
            policies: None,
        },
        input,
        output.clone(),
    );
    let client = async {
        let result = async {
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}));
        wait_for_output(&output, |frames| has_response(frames, "initialize")).await?;
        control.send(
            serde_json::json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}),
        );
        let frames = wait_for_output(&output, |frames| has_response(frames, "new")).await?;
        let session = response(&frames, "new")["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"mode","method":"session/set_mode","params":{"sessionId":session,"modeId":"ask"}}));
        wait_for_output(&output, |frames| has_response(frames, "mode")).await?;
        control.send(serde_json::json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":"update config"}]}}));
        let frames = wait_for_output(&output, |frames| {
            frames
                .iter()
                .any(|f| f["method"] == "session/request_permission")
        })
        .await?;
        assert_eq!(
            std::fs::read_to_string(root.join(".git/config"))?,
            "original contents",
            "staging must not write before approval"
        );
        assert_eq!(
            backend.calls.load(Ordering::SeqCst),
            1,
            "the provider must await approval"
        );
        let question = frames
            .iter()
            .find(|f| f["method"] == "session/request_permission")
            .unwrap();
        if action == "stale" {
            std::fs::write(root.join(".git/config"), "external replacement")?;
        }
        if action == "cancel" {
            control.send(serde_json::json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}));
        } else {
            let option = if action == "stale" {
                "allow_once"
            } else {
                action
            };
            control.send(serde_json::json!({"jsonrpc":"2.0","id":question["id"],"result":{"outcome":{"outcome":"selected","optionId":option}}}));
        }
        wait_for_output(&output, |frames| has_response(frames, "prompt")).await?;
        Ok::<_, anyhow::Error>(())
        }.await;
        control.close();
        result
    };
    let (run, client) = tokio::join!(run, client);
    let (frames, stderr) = run?;
    client.map_err(|e| anyhow::anyhow!("{e}; frames={frames:?}; stderr={stderr}"))?;
    let actual = std::fs::read_to_string(root.join(".git/config"))?;
    assert_eq!(
        actual,
        match action {
            "allow_once" => "approved contents",
            "allow_always" => "second approved contents",
            "stale" => "external replacement",
            _ => "original contents",
        },
        "workspace={} frames={frames:?} stderr={stderr}",
        root.display()
    );
    if action == "cancel" {
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    } else {
        assert_eq!(
            backend.calls.load(Ordering::SeqCst),
            if action == "allow_always" { 3 } else { 2 }
        );
        let results = backend.results.lock().unwrap();
        assert_eq!(
            results.len(),
            if action == "allow_always" { 2 } else { 1 },
            "results={results:?}"
        );
        if action == "allow_once" {
            assert!(results[0].1.contains("wrote "), "results={results:?}");
        }
        if action == "stale" {
            assert!(results[0].1.contains("not applied"), "results={results:?}");
        }
    }
    Ok(())
}
