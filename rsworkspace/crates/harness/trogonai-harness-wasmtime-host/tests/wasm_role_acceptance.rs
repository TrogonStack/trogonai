//! Public acceptance for executable optional component roles.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

use trogonai_harness_wasmtime_host::{
    ComponentRole, ContractPackage, ContractVersion, supported_version, validate_role_registration,
};

#[test]
fn runnable_roles_pass_the_production_registration_gate() {
    for (role, package) in [
        (ComponentRole::Provider, ContractPackage::Provider),
        (ComponentRole::Hook, ContractPackage::Hook),
        (ComponentRole::McpServer, ContractPackage::Mcp),
    ] {
        let version = supported_version(package).expect("a runnable role has a version");
        assert_eq!(
            validate_role_registration(role, package, version),
            Ok(()),
            "runnable {role:?} must reach its production adapter"
        );
    }
}

mod support;

#[path = "support/role_future_drop.rs"]
mod role_future_drop_tests;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{RequestData, RequestOptions, ToolChoice, ToolSelection, VerifiedImages};
use trogonai_harness_host::{CancelToken, LineSocket, LineSocketError, memory::FixedClock};
use trogonai_harness_types::{ModelId, ProviderId};
use trogonai_harness_wasmtime_host::component_roles::{
    RoleLimits,
    hook::{HookComponent, MultiplexerGrant},
    mcp::{Answer, McpCallbacks, McpGrants, McpOutcome, McpServerComponent, client, types as mcp},
    provider::{ProviderComponent, ProviderGrant},
};
use trogonai_harness_wasmtime_host::host_provider_service::{
    HostProviderLease, HostProviderService, LeaseGeneration, ProviderLeaseBinding,
};
use trogonai_harness_wasmtime_host::{InvocationInput, engine};

fn role_artifact(role: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap();
    let name = format!("trogonai-reference-{role}.wasm");
    if let Some(directory) = std::env::var_os("TROGONAI_AGENT_ROLE_ARTIFACT_DIRECTORY") {
        let path = root.join(directory).join(&name);
        assert!(
            path.is_file(),
            "build role artifacts with the serialized roles/build-focused driver"
        );
        support::verify_provenance_at(&path, &name, root);
        path
    } else {
        support::required_component(&name).expect("role component required")
    }
}
use std::sync::atomic::{AtomicUsize, Ordering};
use trogonai_harness_contracts::hook as native_hook;
use trogonai_harness_contracts::hook as native;
use trogonai_harness_contracts::provider::{ProviderAdmission, ProviderAdmissionError, ProviderError, ProviderRequest};
use trogonai_harness_host::trace::{CapturingTraceSink, Tracer};
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::{StepId, ToolCallId, ToolName};
use trogonai_harness_wasmtime_host::component_roles::hook::types as hook;
use trogonai_harness_wasmtime_host::host_provider_service::HostProviderBackend;
use trogonai_harness_wasmtime_host::load_role_component;
use trogonai_harness_wasmtime_host::{Capability, CapabilityAuthority, CapabilityError, ComponentProfile};
use trogonai_harness_wasmtime_host::{InvocationError, InvocationRegistry};

fn hook_invocation() -> native_hook::Invocation {
    native_hook::Invocation::new(native_hook::Scope::ask("workspace"))
}
fn guard(tool: &str) -> native_hook::PreToolUseInput {
    native_hook::PreToolUseInput {
        invocation: hook_invocation(),
        step: trogonai_harness_types::StepId::new(1),
        call_id: trogonai_harness_types::ToolCallId::new("q-call").unwrap(),
        tool: trogonai_harness_types::ToolName::new(tool).unwrap(),
        arguments_json: "{}".to_owned(),
    }
}
fn stop(text: &str) -> native_hook::StopInput {
    native_hook::StopInput {
        invocation: hook_invocation(),
        step: trogonai_harness_types::StepId::new(1),
        assistant_text: text.to_owned(),
        provider_disposition: trogonai_harness_types::Disposition::Completed,
        can_continue: true,
    }
}
fn hooks(components: Vec<HookComponent>) -> anyhow::Result<trogonai_harness_tooling::hooks::HookRuntimeView> {
    trogonai_harness_wasmtime_host::component_roles::hook_native::runtime(
        components,
        Arc::new(trogonai_harness_host::Tracer::disabled()),
    )
}
async fn first_hook() -> anyhow::Result<HookComponent> {
    HookComponent::load(
        &engine()?,
        role_artifact("hook"),
        RoleLimits::default(),
        CancelToken::new(),
        None,
    )
    .await
}
async fn second_hook() -> anyhow::Result<HookComponent> {
    HookComponent::load(
        &engine()?,
        support::required_test_component("trogonai-reference-hook-second.wasm"),
        RoleLimits::default(),
        CancelToken::new(),
        None,
    )
    .await
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn hook_guest_preserves_order_and_event_specific_failure_policy() -> anyhow::Result<()> {
    let runtime = hooks(vec![first_hook().await?, second_hook().await?])?;
    let native_hook::PreToolUseAction::Rewrite { arguments_json } =
        runtime.run_pre_tool_use(guard("read_file")).await?
    else {
        panic!("ordered rewrites required");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&arguments_json)?,
        serde_json::json!({"stages":["first","second"]})
    );
    for tool in ["fail", "trap", "invalid", "block"] {
        let runtime = hooks(vec![first_hook().await?, second_hook().await?])?;
        assert!(
            matches!(
                runtime.run_pre_tool_use(guard(tool)).await,
                Err(_) | Ok(native_hook::PreToolUseAction::Block { .. })
            ),
            "{tool} must deny"
        );
    }
    let runtime = hooks(vec![first_hook().await?, second_hook().await?])?;
    assert!(matches!(runtime.run_stop(stop("invalid")).await,
        native_hook::StopAction::ContinueOnce { context } if context == "second context"));
    runtime
        .run_post_turn_end(native_hook::PostTurnEndInput {
            invocation: hook_invocation(),
            outcome: trogonai_harness_types::TurnPresentationOutcome::Completed,
            provider_disposition: None,
        })
        .await;
    runtime
        .run_attention_required(native_hook::AttentionRequiredInput {
            invocation: hook_invocation(),
            kind: native_hook::AttentionKind::Permission,
        })
        .await;
    let mut component = first_hook().await?;
    let input = hook::StopInput {
        invocation: hook::Invocation {
            scope: hook::Scope {
                kind: hook::ScopeKind::Ask,
                workspace_root: "workspace".to_owned(),
                session: None,
            },
            turn: Some(1),
        },
        step: 1,
        assistant_text: "fail".to_owned(),
        provider_disposition: hook::Disposition::Completed,
        can_continue: true,
    };
    assert!(component.stop(input.clone()).await.is_err());
    assert!(
        component
            .stop(hook::StopInput {
                assistant_text: "continue".to_owned(),
                ..input
            })
            .await
            .is_ok()
    );
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn hook_registration_is_atomic_and_only_advertised_events_are_routed() -> anyhow::Result<()> {
    let engine = engine()?;
    assert!(
        HookComponent::load(
            &engine,
            support::required_test_component("trogonai-reference-hook-invalid.wasm"),
            RoleLimits::default(),
            CancelToken::new(),
            None
        )
        .await
        .is_err()
    );
    assert!(hooks(vec![first_hook().await?, first_hook().await?]).is_err());
    let observer = HookComponent::load(
        &engine,
        support::required_test_component("trogonai-reference-hook-observer-only.wasm"),
        RoleLimits::default(),
        CancelToken::new(),
        None,
    )
    .await?;
    let runtime = hooks(vec![observer])?;
    assert!(matches!(
        runtime.run_pre_tool_use(guard("trap")).await?,
        native_hook::PreToolUseAction::Unchanged
    ));
    assert!(matches!(
        runtime.run_stop(stop("continue")).await,
        native_hook::StopAction::Allow
    ));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn hook_cancellation_and_guest_spin_deny_the_effect_with_a_deadline() -> anyhow::Result<()> {
    let engine = engine()?;
    let cancel = CancelToken::new();
    let component = HookComponent::load(
        &engine,
        role_artifact("hook"),
        RoleLimits::default(),
        cancel.clone(),
        None,
    )
    .await?;
    cancel.cancel();
    let runtime = hooks(vec![component])?;
    assert!(runtime.run_pre_tool_use(guard("read_file")).await.is_err());
    let component = HookComponent::load(
        &engine,
        role_artifact("hook"),
        RoleLimits {
            timeout: Duration::from_millis(250),
            ..RoleLimits::default()
        },
        CancelToken::new(),
        None,
    )
    .await?;
    let runtime = hooks(vec![component])?;
    assert!(runtime.run_pre_tool_use(guard("spin")).await.is_err());
    Ok(())
}

/// A multiplexer socket that records each line instead of reaching one.
struct RecordedSocket {
    sent: Mutex<Vec<(PathBuf, String, Duration)>>,
    answer: Result<(), LineSocketError>,
}

impl RecordedSocket {
    fn answering(answer: Result<(), LineSocketError>) -> Arc<Self> {
        Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            answer,
        })
    }

    fn sent(&self) -> Vec<(PathBuf, String, Duration)> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl LineSocket for RecordedSocket {
    async fn exchange(&self, path: &Path, line: &str, reply_budget: Duration) -> Result<(), LineSocketError> {
        self.sent
            .lock()
            .unwrap()
            .push((path.to_owned(), line.to_owned(), reply_budget));
        self.answer.clone()
    }
}

fn pane_grant(socket: &Arc<RecordedSocket>) -> MultiplexerGrant {
    let endpoint = trogonai_harness_tooling::herdr::Endpoint::new(None, Some("/tmp/herdr.sock"), Some("w1:p1"))
        .expect("a complete endpoint");
    MultiplexerGrant::new(endpoint, Arc::clone(socket) as Arc<dyn LineSocket>)
}

async fn status_hook(grant: Option<MultiplexerGrant>) -> anyhow::Result<HookComponent> {
    HookComponent::load(
        &engine()?,
        support::required_test_component("trogonai-reference-hook-status.wasm"),
        RoleLimits::default(),
        CancelToken::new(),
        grant,
    )
    .await
}

fn wit_invocation() -> hook::Invocation {
    hook::Invocation {
        scope: hook::Scope {
            kind: hook::ScopeKind::Interactive,
            workspace_root: "workspace".to_owned(),
            session: None,
        },
        turn: Some(1),
    }
}

fn turn_end() -> hook::PostTurnEndInput {
    hook::PostTurnEndInput {
        invocation: wit_invocation(),
        outcome: hook::TurnPresentationOutcome::Completed,
        provider_disposition: None,
    }
}

fn attention(kind: hook::AttentionKind) -> hook::AttentionRequiredInput {
    hook::AttentionRequiredInput {
        invocation: wit_invocation(),
        kind,
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn a_status_hook_reports_to_the_pane_it_was_granted() -> anyhow::Result<()> {
    let socket = RecordedSocket::answering(Ok(()));
    let mut component = status_hook(Some(pane_grant(&socket))).await?;
    component.post_turn_end(turn_end()).await?;
    let sent = socket.sent();
    assert_eq!(sent.len(), 1);
    let (path, line, budget) = &sent[0];
    assert_eq!(path, Path::new("/tmp/herdr.sock"));
    assert_eq!(*budget, trogonai_harness_tooling::herdr::REPLY_BUDGET);
    let request: serde_json::Value = serde_json::from_str(line)?;
    assert_eq!(request["params"]["pane_id"], "w1:p1");
    assert_eq!(request["method"], "pane.report_agent");
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn without_a_grant_a_status_hook_still_runs_and_reaches_nothing() -> anyhow::Result<()> {
    let mut component = status_hook(None).await?;
    // The instance survives a refusal it handled, so later events still run.
    for _ in 0..2 {
        let refused = component
            .post_turn_end(turn_end())
            .await
            .expect_err("the guest is told there is no pane");
        assert!(refused.to_string().contains("NoPane"), "{refused}");
    }
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn a_multiplexer_that_is_not_listening_is_named_to_the_guest() -> anyhow::Result<()> {
    let socket = RecordedSocket::answering(Err(LineSocketError::NotConnected("/tmp/herdr.sock".to_owned())));
    let mut component = status_hook(Some(pane_grant(&socket))).await?;
    let refused = component
        .post_turn_end(turn_end())
        .await
        .expect_err("nothing is listening");
    // wit-bindgen names a WIT enum case by its WIT spelling.
    assert!(refused.to_string().contains("not-connected"), "{refused}");
    assert_eq!(socket.sent().len(), 1);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn a_line_with_a_newline_or_over_the_limit_never_reaches_the_socket() -> anyhow::Result<()> {
    let socket = RecordedSocket::answering(Ok(()));
    let mut component = status_hook(Some(pane_grant(&socket))).await?;
    for kind in [hook::AttentionKind::Permission, hook::AttentionKind::Question] {
        let refused = component
            .attention_required(attention(kind))
            .await
            .expect_err("the host refuses the line");
        assert!(refused.to_string().contains("invalid-line"), "{refused}");
    }
    assert!(socket.sent().is_empty());
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn lifecycle_events_reach_a_status_hook_with_what_they_carry() -> anyhow::Result<()> {
    let socket = RecordedSocket::answering(Ok(()));
    let mut component = status_hook(Some(pane_grant(&socket))).await?;
    let in_session = |turn: Option<u64>| hook::Invocation {
        scope: hook::Scope {
            kind: hook::ScopeKind::Interactive,
            workspace_root: "workspace".to_owned(),
            session: Some("r-sessionX".to_owned()),
        },
        turn,
    };
    component
        .session_start(hook::SessionStartInput {
            invocation: in_session(None),
            resumable: false,
        })
        .await?;
    component
        .turn_start(hook::TurnStartInput {
            invocation: in_session(Some(7)),
        })
        .await?;
    component
        .session_end(hook::SessionEndInput {
            invocation: in_session(None),
        })
        .await?;
    let reported: Vec<serde_json::Value> = socket
        .sent()
        .iter()
        .map(|(_, line, _)| serde_json::from_str(line))
        .collect::<Result<_, _>>()?;
    assert_eq!(
        reported,
        [
            serde_json::json!({"event": "session-start", "session": "r-sessionX", "turn": null, "resumable": false}),
            serde_json::json!({"event": "turn-start", "session": "r-sessionX", "turn": 7, "resumable": null}),
            serde_json::json!({"event": "session-end", "session": "r-sessionX", "turn": null, "resumable": null}),
        ]
    );
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn an_unadvertised_lifecycle_event_is_refused_before_the_guest_runs() -> anyhow::Result<()> {
    let mut first = first_hook().await?;
    let refused = first
        .turn_start(hook::TurnStartInput {
            invocation: wit_invocation(),
        })
        .await
        .expect_err("the first reference hook advertises no TurnStart");
    assert!(refused.to_string().contains("TurnStart"), "{refused}");
    Ok(())
}

async fn herdr_hook(grant: Option<MultiplexerGrant>) -> anyhow::Result<HookComponent> {
    HookComponent::load(
        &engine()?,
        support::required_component("trogonai-herdr-hook.wasm").expect("built Herdr hook component"),
        RoleLimits::default(),
        CancelToken::new(),
        grant,
    )
    .await
}

fn herdr_invocation(kind: hook::ScopeKind, turn: Option<u64>) -> hook::Invocation {
    hook::Invocation {
        scope: hook::Scope {
            kind,
            workspace_root: "workspace".to_owned(),
            session: Some("r-sessionX".to_owned()),
        },
        turn,
    }
}

/// Each recorded line as `method` plus the params that matter to Herdr.
fn herdr_lines(socket: &RecordedSocket) -> Vec<serde_json::Value> {
    socket
        .sent()
        .iter()
        .map(|(_, line, _)| serde_json::from_str(line).expect("one JSON object per line"))
        .collect()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-herdr-hook.wasm")]
#[tokio::test]
async fn the_herdr_hook_claims_its_pane_reports_each_turn_and_releases_it() -> anyhow::Result<()> {
    let socket = RecordedSocket::answering(Ok(()));
    let mut herdr = herdr_hook(Some(pane_grant(&socket))).await?;
    let interactive = |turn| herdr_invocation(hook::ScopeKind::Interactive, turn);
    herdr
        .session_start(hook::SessionStartInput {
            invocation: interactive(None),
            resumable: true,
        })
        .await?;
    herdr
        .turn_start(hook::TurnStartInput {
            invocation: interactive(Some(1)),
        })
        .await?;
    herdr
        .attention_required(hook::AttentionRequiredInput {
            invocation: interactive(Some(1)),
            kind: hook::AttentionKind::Permission,
        })
        .await?;
    herdr
        .post_turn_end(hook::PostTurnEndInput {
            invocation: interactive(Some(1)),
            outcome: hook::TurnPresentationOutcome::Completed,
            provider_disposition: None,
        })
        .await?;
    herdr
        .session_end(hook::SessionEndInput {
            invocation: interactive(None),
        })
        .await?;

    let report = |state: &str| {
        serde_json::json!({"method": "pane.report_agent", "params": {
            "pane_id": "w1:p1", "source": "custom:trogonai", "agent": "trogonai", "state": state}})
    };
    let mut blocked = report("blocked");
    blocked["params"]["custom_status"] = "permission".into();
    assert_eq!(
        herdr_lines(&socket),
        [
            // Herdr takes a session only from a reporter already holding the pane.
            report("idle"),
            serde_json::json!({"method": "pane.rename", "params": {"pane_id": "w1:p1", "label": "trogonai"}}),
            serde_json::json!({"method": "agent.rename", "params": {"target": "w1:p1", "name": "trogonai"}}),
            serde_json::json!({"method": "pane.report_agent_session", "params": {
                "pane_id": "w1:p1", "source": "custom:trogonai", "agent": "trogonai",
                "agent_session_id": "r-sessionX",
                "resume_argv": ["trogonai", "--resume", "r-sessionX"]}}),
            report("working"),
            blocked,
            report("idle"),
            serde_json::json!({"method": "agent.rename", "params": {"target": "w1:p1", "name": null}}),
            serde_json::json!({"method": "pane.clear_agent_authority", "params": {"pane_id": "w1:p1", "source": "custom:trogonai"}}),
            serde_json::json!({"method": "pane.rename", "params": {"pane_id": "w1:p1", "label": null}}),
        ]
        .iter()
        .enumerate()
        .map(|(index, line)| {
            // Ids count every request this instance sent, from 1, never reused.
            let mut line = line.clone();
            line["id"] = (index + 1).to_string().into();
            line
        })
        .collect::<Vec<_>>()
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-herdr-hook.wasm")]
#[tokio::test]
async fn a_fresh_session_is_not_offered_for_resume_until_it_is_on_disk() -> anyhow::Result<()> {
    let socket = RecordedSocket::answering(Ok(()));
    let mut herdr = herdr_hook(Some(pane_grant(&socket))).await?;
    herdr
        .session_start(hook::SessionStartInput {
            invocation: herdr_invocation(hook::ScopeKind::Interactive, None),
            resumable: false,
        })
        .await?;
    let methods: Vec<_> = herdr_lines(&socket)
        .iter()
        .map(|line| line["method"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(methods, ["pane.report_agent", "pane.rename", "agent.rename"]);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-herdr-hook.wasm")]
#[tokio::test]
async fn a_subagent_or_editor_turn_reports_nothing_to_the_pane() -> anyhow::Result<()> {
    let socket = RecordedSocket::answering(Ok(()));
    let mut herdr = herdr_hook(Some(pane_grant(&socket))).await?;
    for kind in [hook::ScopeKind::Subagent(1), hook::ScopeKind::Acp] {
        herdr
            .turn_start(hook::TurnStartInput {
                invocation: herdr_invocation(kind, Some(1)),
            })
            .await?;
    }
    assert!(socket.sent().is_empty());
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-herdr-hook.wasm")]
#[tokio::test]
async fn a_missing_or_silent_herdr_never_fails_a_hook() -> anyhow::Result<()> {
    let refusing = RecordedSocket::answering(Err(LineSocketError::NotConnected("/tmp/herdr.sock".to_owned())));
    let mut herdr = herdr_hook(Some(pane_grant(&refusing))).await?;
    herdr
        .session_end(hook::SessionEndInput {
            invocation: herdr_invocation(hook::ScopeKind::Interactive, None),
        })
        .await?;
    // One refusal does not stop the release after it.
    assert_eq!(refusing.sent().len(), 3);

    let mut ungranted = herdr_hook(None).await?;
    ungranted
        .turn_start(hook::TurnStartInput {
            invocation: herdr_invocation(hook::ScopeKind::Interactive, Some(1)),
        })
        .await?;
    Ok(())
}

fn scope() -> InvocationInput {
    InvocationInput {
        session: "role-session".to_owned(),
        turn: 1,
        call: None,
        workspaces: vec![],
        max_input_bytes: 1 << 20,
        max_result_bytes: 1 << 20,
        deadline_after: Some(Duration::from_secs(10)),
    }
}
fn request(text: &str) -> RequestData {
    RequestData {
        model: ModelId::new("reference/offline").unwrap(),
        instructions: vec![],
        messages: vec![trogonai_harness_types::Message::user(text)],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::None,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}
fn provider(lease: HostProviderLease, cancel: CancelToken, limits: RoleLimits) -> anyhow::Result<ProviderComponent> {
    let grant = ProviderGrant::new(
        ProviderId::Gateway,
        ModelId::new("reference/offline")?,
        scope(),
        lease,
        Arc::new(FixedClock::new()),
        cancel,
    )?;
    ProviderComponent::load(&engine()?, role_artifact("provider"), grant, limits)
}
fn lease() -> HostProviderLease {
    HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Gateway,
        LeaseGeneration::new(1),
        None,
    ))
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_guest_runs_through_the_production_backend_and_host_service() -> anyhow::Result<()> {
    let lease = lease();
    let component = provider(lease.clone(), CancelToken::new(), RoleLimits::default())?;
    let service = HostProviderService::new(
        ProviderId::Gateway,
        Arc::new(component),
        lease,
        Arc::new(FixedClock::new()),
    );
    assert_eq!(service.models().await?, [ModelId::new("reference/offline")?]);
    let data = request("hello");
    let stream = service
        .stream(trogonai_harness_contracts::provider::ProviderRequest {
            model: data.model,
            messages: data.messages,
            tools: vec![],
            selected_dynamic: vec![],
            tool_choice: data.tool_choice,
            options: data.options,
            images: data.images,
        })
        .await?;
    let events: Vec<_> = stream.collect().await;
    assert_eq!(events.len(), 2);
    assert!(
        matches!(&events[0], Ok(trogonai_harness_contracts::StreamEvent::Content(value)) if value == "offline reference")
    );
    assert!(matches!(
        &events[1],
        Ok(trogonai_harness_contracts::StreamEvent::Finished(_))
    ));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_role_refuses_bypassed_admission_wrong_model_revocation_and_capacity() -> anyhow::Result<()> {
    let component = provider(lease(), CancelToken::new(), RoleLimits::default())?;
    assert!(
        component
            .turn(request("bypass"))
            .await
            .unwrap_err()
            .to_string()
            .contains("bypassed")
    );
    let mut wrong = request("hello");
    wrong.model = ModelId::new("other/model")?;
    assert!(component.turn(wrong).await.is_err());
    let revoked_lease = lease();
    let component = provider(revoked_lease.clone(), CancelToken::new(), RoleLimits::default())?;
    revoked_lease.revoke();
    assert!(component.turn(request("hello")).await.is_err());
    let cancel = CancelToken::new();
    let component = provider(lease(), cancel.clone(), RoleLimits::default())?;
    cancel.cancel();
    assert!(component.turn(request("hello")).await.is_err());
    let component = provider(
        lease(),
        CancelToken::new(),
        RoleLimits {
            frames: 1,
            ..RoleLimits::default()
        },
    )?;
    assert!(component.turn(request("hello")).await.is_err());
    Ok(())
}

#[derive(Default)]
struct Callbacks {
    progress: Mutex<Vec<u64>>,
    input: Mutex<Vec<u64>>,
}
#[async_trait]
impl McpCallbacks for Callbacks {
    async fn progress(&self, request: u64, _: mcp::ProgressEvent) -> Result<(), mcp::McpError> {
        self.progress.lock().unwrap().push(request);
        Ok(())
    }
    async fn elicit(
        &self,
        request: u64,
        _: mcp::ElicitationRequest,
    ) -> Result<mcp::ElicitationResponse, mcp::McpError> {
        self.input.lock().unwrap().push(request);
        Ok(mcp::ElicitationResponse::Accept(Some("{}".to_owned())))
    }
}
async fn server(
    grants: McpGrants,
    limits: RoleLimits,
    callbacks: Arc<Callbacks>,
    cancel: CancelToken,
) -> anyhow::Result<McpServerComponent> {
    let mut server = McpServerComponent::load(
        &engine()?,
        role_artifact("mcp-server"),
        limits,
        cancel,
        grants,
        callbacks,
    )
    .await?;
    server
        .initialize(mcp::InitializeRequest {
            protocol: mcp::Protocol::Modern,
            client_name: "offline-test".to_owned(),
            client_version: "1".to_owned(),
        })
        .await?;
    server.list_tools().await?;
    Ok(server)
}
fn call(name: &str) -> mcp::ToolCall {
    mcp::ToolCall {
        name: name.to_owned(),
        arguments_json: "{}".to_owned(),
    }
}
fn filter() -> client::WatchFilter {
    client::WatchFilter {
        catalogs: vec![client::CatalogKind::Tools],
        resource_uris: vec![],
    }
}
fn grants() -> McpGrants {
    McpGrants {
        progress: true,
        form_input: true,
        subscriptions: true,
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn mcp_server_guest_callbacks_continuations_and_repeated_calls_release_ownership() -> anyhow::Result<()> {
    let callbacks = Arc::new(Callbacks::default());
    let mut server = server(grants(), RoleLimits::default(), callbacks.clone(), CancelToken::new()).await?;
    for _ in 0..20 {
        assert!(matches!(server.call_tool(call("echo")).await?, McpOutcome::Settled(_)));
        assert_eq!(server.ownership(), (0, 0, 0));
        let McpOutcome::InputRequired(id, questions) = server.call_tool(call("ask")).await? else {
            panic!("continuation required");
        };
        assert_eq!(questions.len(), 1);
        assert_eq!(server.ownership(), (1, 0, 0));
        assert!(matches!(
            server
                .resume(
                    id,
                    vec![Answer {
                        id: questions[0].id.clone(),
                        response: mcp::ElicitationResponse::Accept(Some("{}".to_owned()))
                    }]
                )
                .await?,
            McpOutcome::Settled(_)
        ));
        assert!(server.resume(id, vec![]).await.is_err());
        assert_eq!(server.ownership(), (0, 0, 0));
    }
    assert!(matches!(
        server.call_tool(call("elicit")).await?,
        McpOutcome::Settled(_)
    ));
    assert_eq!(callbacks.input.lock().unwrap().len(), 1);
    {
        let ids = callbacks.progress.lock().unwrap();
        assert_eq!(ids.len(), 41);
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    }
    server.shutdown().await?;
    assert_eq!(server.ownership(), (0, 0, 0));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn mcp_subscriptions_cancel_and_drain_with_bounded_reusable_capacity() -> anyhow::Result<()> {
    let mut server = server(
        grants(),
        RoleLimits {
            subscriptions: 1,
            continuations: 1,
            ..RoleLimits::default()
        },
        Arc::new(Callbacks::default()),
        CancelToken::new(),
    )
    .await?;
    for _ in 0..20 {
        let id = server.subscribe(filter()).await?;
        assert_eq!(server.ownership().1, 1);
        assert!(server.subscribe(filter()).await.is_err());
        let events = server.drain_subscription(id).await?;
        assert_eq!(events.len(), 1);
        assert_eq!(server.ownership(), (0, 0, 0));
        let id = server.subscribe(filter()).await?;
        server.cancel_subscription(id)?;
        assert!(server.cancel_subscription(id).is_err());
        assert_eq!(server.ownership(), (0, 0, 0));
    }
    let McpOutcome::InputRequired(id, _) = server.call_tool(call("ask")).await? else {
        panic!("continuation required");
    };
    server.abandon(id).await?;
    assert!(server.abandon(id).await.is_err());
    assert_eq!(server.ownership(), (0, 0, 0));
    server.shutdown().await?;
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn mcp_denied_callbacks_cancellation_and_wrong_continuation_answers_fail_closed() -> anyhow::Result<()> {
    let callbacks = Arc::new(Callbacks::default());
    let mut denied = server(
        McpGrants::default(),
        RoleLimits::default(),
        callbacks.clone(),
        CancelToken::new(),
    )
    .await?;
    assert!(denied.subscribe(filter()).await.is_err());
    assert!(denied.call_tool(call("elicit")).await.is_err());
    assert!(callbacks.progress.lock().unwrap().is_empty());
    assert!(callbacks.input.lock().unwrap().is_empty());
    assert_eq!(denied.ownership(), (0, 0, 0));
    let cancel = CancelToken::new();
    let mut cancelled = server(grants(), RoleLimits::default(), callbacks.clone(), cancel.clone()).await?;
    cancel.cancel();
    assert!(cancelled.call_tool(call("echo")).await.is_err());
    assert_eq!(cancelled.ownership(), (0, 0, 0));
    let mut wrong = server(grants(), RoleLimits::default(), callbacks, CancelToken::new()).await?;
    let McpOutcome::InputRequired(id, _) = wrong.call_tool(call("ask")).await? else {
        panic!("continuation required");
    };
    assert!(
        wrong
            .resume(
                id,
                vec![Answer {
                    id: "wrong".to_owned(),
                    response: mcp::ElicitationResponse::Decline
                }]
            )
            .await
            .is_err()
    );
    assert_eq!(wrong.ownership(), (0, 0, 0));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn rejecting_outer_provider_admission_prevents_guest_turn_invocation() -> anyhow::Result<()> {
    struct Reject(AtomicUsize);
    impl ProviderAdmission for Reject {
        fn admit(&self) -> Result<(), ProviderAdmissionError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ProviderAdmissionError::Refused("outer refusal".to_owned()))
        }
    }
    let component = provider(lease(), CancelToken::new(), RoleLimits::default())?;
    let data = request("bypass");
    let gate = Reject(AtomicUsize::new(0));
    let result = component
        .stream_admitted(
            ProviderRequest {
                model: data.model,
                messages: data.messages,
                tools: vec![],
                selected_dynamic: vec![],
                tool_choice: data.tool_choice,
                options: data.options,
                images: data.images,
            },
            &gate,
        )
        .await;
    assert_eq!(
        gate.0.load(Ordering::SeqCst),
        1,
        "outer admission must run before guest's observable bypass error: {:?}",
        result.as_ref().err()
    );
    assert!(
        matches!(result, Err(ProviderError::Unauthorized(value)) if value.contains("outer refusal")),
        "guest bypass must never run after rejected outer admission"
    );
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn mcp_continuation_identity_cannot_cross_client_connections() -> anyhow::Result<()> {
    let mut first = server(
        grants(),
        RoleLimits::default(),
        Arc::new(Callbacks::default()),
        CancelToken::new(),
    )
    .await?;
    let mut second = server(
        grants(),
        RoleLimits::default(),
        Arc::new(Callbacks::default()),
        CancelToken::new(),
    )
    .await?;
    let McpOutcome::InputRequired(first_id, _) = first.call_tool(call("ask")).await? else {
        panic!("continuation required");
    };
    let McpOutcome::InputRequired(second_id, _) = second.call_tool(call("ask")).await? else {
        panic!("continuation required");
    };
    assert!(
        second
            .resume(
                first_id,
                vec![Answer {
                    id: "confirm".to_owned(),
                    response: mcp::ElicitationResponse::Accept(Some("{}".to_owned()))
                }]
            )
            .await
            .is_err(),
        "another connection's continuation identity must not resume this connection"
    );
    first.abandon(first_id).await?;
    second.abandon(second_id).await?;
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn role_loaders_refuse_mixed_or_wrong_worlds_without_linking_ambient_authority() -> anyhow::Result<()> {
    let engine = engine()?;
    assert!(
        HookComponent::load(
            &engine,
            role_artifact("provider"),
            RoleLimits::default(),
            CancelToken::new(),
            None
        )
        .await
        .is_err()
    );
    let grant = ProviderGrant::new(
        ProviderId::Gateway,
        ModelId::new("reference/offline")?,
        scope(),
        lease(),
        Arc::new(FixedClock::new()),
        CancelToken::new(),
    )?;
    assert!(ProviderComponent::load(&engine, role_artifact("mcp-server"), grant, RoleLimits::default()).is_err());
    assert!(
        McpServerComponent::load(
            &engine,
            role_artifact("hook"),
            RoleLimits::default(),
            CancelToken::new(),
            grants(),
            Arc::new(Callbacks::default())
        )
        .await
        .is_err()
    );
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn component_hooks_register_into_the_canonical_native_hook_runtime() -> anyhow::Result<()> {
    let runtime = trogonai_harness_wasmtime_host::component_roles::hook_native::runtime(
        vec![first_hook().await?, second_hook().await?],
        Arc::new(trogonai_harness_host::Tracer::disabled()),
    )?;
    let input = native::PreToolUseInput {
        invocation: native::Invocation::new(native::Scope::ask("workspace")),
        step: StepId::new(1),
        call_id: ToolCallId::new("call-native")?,
        tool: ToolName::new("read_file")?,
        arguments_json: "{}".to_owned(),
    };
    let native::PreToolUseAction::Rewrite { arguments_json } = runtime.run_pre_tool_use(input).await? else {
        panic!("native runtime must drive the component exports");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&arguments_json)?,
        serde_json::json!({"stages":["first","second"]})
    );
    let observer = HookComponent::load(
        &engine()?,
        support::required_test_component("trogonai-reference-hook-observer-only.wasm"),
        RoleLimits::default(),
        CancelToken::new(),
        None,
    )
    .await?;
    let runtime = trogonai_harness_wasmtime_host::component_roles::hook_native::runtime(
        vec![observer],
        Arc::new(trogonai_harness_host::Tracer::disabled()),
    )?;
    assert!(!runtime.has_pre_tool_use());
    assert!(!runtime.has_stop());
    assert!(runtime.has_post_turn_end());
    assert!(!runtime.has_attention_required());
    Ok(())
}

fn prepare(turn_guidance: &str) -> native::PrepareRequestInput {
    native::PrepareRequestInput {
        invocation: hook_invocation(),
        model: "gpt".to_owned(),
        system_prompt: "shipped".to_owned(),
        turn_guidance: turn_guidance.to_owned(),
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn component_request_preparers_chain_and_a_broken_one_keeps_the_instructions() -> anyhow::Result<()> {
    let runtime = hooks(vec![first_hook().await?, second_hook().await?])?;
    assert!(runtime.has_prepare_request());

    assert_eq!(
        runtime.run_prepare_request(prepare("guide")).await,
        native::PrepareRequestAction::Replace {
            system_prompt: Some("shipped +first +second".to_owned()),
            turn_guidance: Some("guide +first for gpt +second for gpt".to_owned()),
        }
    );
    for broken in ["fail", "trap", "oversize"] {
        let runtime = hooks(vec![first_hook().await?])?;
        assert_eq!(
            runtime.run_prepare_request(prepare(broken)).await,
            native::PrepareRequestAction::Unchanged,
            "a {broken} preparer leaves the turn's instructions alone"
        );
    }
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn mcp_component_resource_features_use_advertised_capabilities_and_request_callbacks() -> anyhow::Result<()> {
    let callbacks = Arc::new(Callbacks::default());
    let mut server = server(grants(), RoleLimits::default(), callbacks.clone(), CancelToken::new()).await?;
    let McpOutcome::Settled(client::Response::Resources(page)) =
        server.feature(client::FeatureRequest::ListResources(None)).await?
    else {
        panic!("typed resource catalog required");
    };
    assert_eq!(page.items.len(), 1);
    let McpOutcome::Settled(client::Response::ResourceContents(contents)) = server
        .feature(client::FeatureRequest::ReadResource(page.items[0].uri.clone()))
        .await?
    else {
        panic!("typed resource contents required");
    };
    assert!(matches!(&contents[0].data, mcp::ResourceData::Text(value) if value == "offline resource"));
    assert!(server.feature(client::FeatureRequest::ListPrompts(None)).await.is_err());
    assert_eq!(callbacks.progress.lock().unwrap().len(), 2);
    assert_eq!(server.ownership(), (0, 0, 0));
    server.shutdown().await?;
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn generic_role_registration_refuses_an_artifact_exporting_another_role() -> anyhow::Result<()> {
    let engine = engine()?;
    assert!(
        load_role_component(
            &engine,
            role_artifact("provider"),
            ComponentRole::Hook,
            ContractPackage::Hook,
            ContractVersion::V0_3_0
        )
        .is_err(),
        "generic role registration must verify world identity before admitting an artifact"
    );
    Ok(())
}

struct RejectedWorldScratch(std::path::PathBuf);

impl RejectedWorldScratch {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "trogonai-rejected-world-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("test-owned rejected-world scratch");
        Self(path)
    }

    fn component(&self, import: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = self
            .0
            .join(format!("rejected-{}.wasm", import.replace([':', '/', '@'], "-")));
        std::fs::write(&path, bytes).expect("rejected world bytes");
        path
    }
}

impl Drop for RejectedWorldScratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn optional_role_loaders_refuse_http_legacy_mcp_and_unknown_imports() -> anyhow::Result<()> {
    let scratch = RejectedWorldScratch::new();
    let engine = engine()?;
    for import in [
        "wasi:http/client@0.3.0",
        "wasi:filesystem/types@0.3.0",
        "trogonstack:trogonai-mcp/host-callbacks@0.2.0",
        "unknown:capability/api@0.1.0",
    ] {
        let path = scratch.component(
            import,
            &wat::parse_str(format!("(component (import \"{import}\" (instance)))"))?,
        );
        let hook = HookComponent::load(&engine, &path, RoleLimits::default(), CancelToken::new(), None).await;
        let grant = ProviderGrant::new(
            ProviderId::Gateway,
            ModelId::new("reference/offline")?,
            scope(),
            lease(),
            Arc::new(FixedClock::new()),
            CancelToken::new(),
        )?;
        let provider = ProviderComponent::load(&engine, &path, grant, RoleLimits::default());
        let mcp = McpServerComponent::load(
            &engine,
            &path,
            RoleLimits::default(),
            CancelToken::new(),
            grants(),
            Arc::new(Callbacks::default()),
        )
        .await;
        assert!(
            hook.is_err() && provider.is_err() && mcp.is_err(),
            "unadmitted import {import}"
        );
    }
    Ok(())
}

#[test]
fn provider_authority_is_separate_opt_in_and_never_grants_tool_or_application_access() {
    let authority = CapabilityAuthority::new(ComponentProfile::Provider);
    let empty = authority.snapshot();
    assert!(empty.declared(Capability::ProviderTurn));
    assert!(!empty.declared(Capability::ToolCall));
    assert!(!empty.granted(Capability::ProviderTurn));
    assert!(!empty.available(Capability::ProviderTurn));
    assert_eq!(authority.grant(Capability::ToolCall), Err(CapabilityError::Undeclared));
    assert_eq!(
        authority.grant(Capability::OutboundHttp),
        Err(CapabilityError::Undeclared)
    );
    assert_eq!(
        authority.set_available(Capability::ProviderTurn, true),
        Err(CapabilityError::NotGranted)
    );
    authority.grant(Capability::ProviderTurn).unwrap();
    assert!(authority.snapshot().granted(Capability::ProviderTurn));
    assert!(!authority.snapshot().available(Capability::ProviderTurn));
    authority.set_available(Capability::ProviderTurn, true).unwrap();
    assert_eq!(
        authority.snapshot().advertised().collect::<Vec<_>>(),
        [Capability::ProviderTurn]
    );
    for profile in [
        ComponentProfile::Core,
        ComponentProfile::Terminal,
        ComponentProfile::Embed,
        ComponentProfile::Tool,
    ] {
        let authority = CapabilityAuthority::new(profile);
        assert!(!authority.snapshot().declared(Capability::ProviderTurn));
        assert_eq!(
            authority.grant(Capability::ProviderTurn),
            Err(CapabilityError::Undeclared)
        );
        assert_eq!(
            authority.set_available(Capability::ProviderTurn, true),
            Err(CapabilityError::Undeclared)
        );
    }
}

#[test]
fn provider_invocations_refuse_unavailable_and_revoked_host_authority() {
    let registry = InvocationRegistry::default();
    let authority = CapabilityAuthority::new(ComponentProfile::Provider);
    assert!(matches!(
        registry.begin(scope(), &authority, Capability::ProviderTurn),
        Err(InvocationError::Unavailable)
    ));
    authority.grant(Capability::ProviderTurn).unwrap();
    assert!(matches!(
        registry.begin(scope(), &authority, Capability::ProviderTurn),
        Err(InvocationError::Unavailable)
    ));
    authority.set_available(Capability::ProviderTurn, true).unwrap();
    let first = registry.begin(scope(), &authority, Capability::ProviderTurn).unwrap();
    assert_eq!(first.ensure_live(&authority), Ok(()));
    authority.set_available(Capability::ProviderTurn, false).unwrap();
    assert_eq!(first.ensure_live(&authority), Err(InvocationError::Revoked));
    drop(first);
    assert!(matches!(
        registry.begin(scope(), &authority, Capability::ProviderTurn),
        Err(InvocationError::Unavailable)
    ));
    authority.set_available(Capability::ProviderTurn, true).unwrap();
    assert!(matches!(
        registry.begin(scope(), &authority, Capability::ProviderTurn),
        Err(InvocationError::Duplicate)
    ));
    let second = registry
        .begin(
            InvocationInput { turn: 2, ..scope() },
            &authority,
            Capability::ProviderTurn,
        )
        .unwrap();
    authority.revoke(Capability::ProviderTurn).unwrap();
    assert_eq!(second.ensure_live(&authority), Err(InvocationError::Revoked));
    assert!(!authority.snapshot().granted(Capability::ProviderTurn));
    assert!(!authority.snapshot().available(Capability::ProviderTurn));
    drop(second);
    assert!(matches!(
        registry.begin(scope(), &authority, Capability::ProviderTurn),
        Err(InvocationError::Unavailable)
    ));
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_returns_first_content_before_terminal_and_drop_releases_the_guest_owner() -> anyhow::Result<()> {
    let component = provider(
        lease(),
        CancelToken::new(),
        RoleLimits {
            timeout: Duration::from_secs(2),
            ..RoleLimits::default()
        },
    )?;
    let data = request("content-then-wait");
    let admission = trogonai_harness_wasmtime_host::host_provider_adapter::HostProviderAdmission::default();
    let mut stream = component
        .stream_admitted(
            trogonai_harness_contracts::provider::ProviderRequest {
                model: data.model,
                messages: data.messages,
                tools: vec![],
                selected_dynamic: vec![],
                tool_choice: data.tool_choice,
                options: data.options,
                images: data.images,
            },
            &admission,
        )
        .await?;
    assert!(
        matches!(stream.next().await, Some(Ok(trogonai_harness_contracts::StreamEvent::Content(value)))
        if value == "offline reference")
    );
    assert_eq!(component.active_invocations(), 1);
    drop(stream);
    tokio::time::timeout(Duration::from_secs(2), async {
        while component.active_invocations() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}

#[test]
fn provider_grant_refuses_wrong_route_stale_or_expired_lease_and_invalid_scope() {
    let model = ModelId::new("reference/offline").unwrap();
    let wrong = HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Codex,
        LeaseGeneration::new(1),
        None,
    ));
    assert!(
        ProviderGrant::new(
            ProviderId::Gateway,
            model.clone(),
            scope(),
            wrong,
            Arc::new(FixedClock::new()),
            CancelToken::new()
        )
        .is_err()
    );
    let stale = lease();
    stale.rotate_to(LeaseGeneration::new(2));
    assert!(
        ProviderGrant::new(
            ProviderId::Gateway,
            model.clone(),
            scope(),
            stale,
            Arc::new(FixedClock::new()),
            CancelToken::new()
        )
        .is_err()
    );
    let expired = HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Gateway,
        LeaseGeneration::new(1),
        Some(UnixMillis::new(0)),
    ));
    assert!(
        ProviderGrant::new(
            ProviderId::Gateway,
            model.clone(),
            scope(),
            expired,
            Arc::new(FixedClock::new()),
            CancelToken::new()
        )
        .is_err()
    );
    for invalid in [
        InvocationInput {
            session: String::new(),
            ..scope()
        },
        InvocationInput {
            max_input_bytes: 0,
            ..scope()
        },
        InvocationInput {
            workspaces: vec!["../outside".to_owned()],
            ..scope()
        },
        InvocationInput {
            call: Some("tool-call".to_owned()),
            ..scope()
        },
    ] {
        assert!(
            ProviderGrant::new(
                ProviderId::Gateway,
                model.clone(),
                invalid,
                lease(),
                Arc::new(FixedClock::new()),
                CancelToken::new()
            )
            .is_err()
        );
    }
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn component_observer_failures_are_diagnosed_without_suppressing_later_handlers() -> anyhow::Result<()> {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::new(Arc::new(FixedClock::new())).with_sink(sink.clone()));
    let runtime = trogonai_harness_wasmtime_host::component_roles::hook_native::runtime(
        vec![first_hook().await?, second_hook().await?],
        tracer,
    )?;
    runtime
        .run_post_turn_end(native_hook::PostTurnEndInput {
            invocation: hook_invocation(),
            outcome: trogonai_harness_types::TurnPresentationOutcome::Failed,
            provider_disposition: None,
        })
        .await;
    runtime
        .run_attention_required(native_hook::AttentionRequiredInput {
            invocation: hook_invocation(),
            kind: native_hook::AttentionKind::Question,
        })
        .await;
    let finished: Vec<_> = sink
        .lines()
        .into_iter()
        .filter(|line| line.contains("handler_finish"))
        .collect();
    assert_eq!(finished.len(), 4);
    for [first, second] in finished.as_chunks::<2>().0 {
        assert!(first.contains("handler=reference-first") && first.contains("outcome=error"));
        assert!(second.contains("handler=reference-second") && second.contains("outcome=ok"));
    }
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn mcp_subscription_identity_cannot_cancel_another_client_connection() -> anyhow::Result<()> {
    let mut first = server(
        grants(),
        RoleLimits::default(),
        Arc::new(Callbacks::default()),
        CancelToken::new(),
    )
    .await?;
    let mut second = server(
        grants(),
        RoleLimits::default(),
        Arc::new(Callbacks::default()),
        CancelToken::new(),
    )
    .await?;
    let first_id = first.subscribe(filter()).await?;
    let second_id = second.subscribe(filter()).await?;
    assert!(second.cancel_subscription(first_id).is_err());
    assert_eq!(second.ownership().1, 1);
    first.cancel_subscription(first_id)?;
    second.cancel_subscription(second_id)?;
    first.shutdown().await?;
    second.shutdown().await?;
    assert_eq!(first.ownership(), (0, 0, 0));
    assert_eq!(second.ownership(), (0, 0, 0));
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn unpolled_provider_stream_deadline_releases_its_owner_without_losing_the_terminal_error() -> anyhow::Result<()>
{
    let component = provider(
        lease(),
        CancelToken::new(),
        RoleLimits {
            timeout: Duration::from_millis(500),
            ..RoleLimits::default()
        },
    )?;
    let mut stream = component.stream_request(request("content-then-wait"))?;
    tokio::time::timeout(Duration::from_secs(3), async {
        while component.active_invocations() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(matches!(
        stream.next().await,
        Some(Ok(trogonai_harness_contracts::StreamEvent::Content(_)))
    ));
    assert!(matches!(stream.next().await, Some(Err(_))));
    assert!(stream.next().await.is_none());
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_stream_without_a_terminal_outcome_preserves_its_malformed_error() -> anyhow::Result<()> {
    let cancel = CancelToken::new();
    let component = provider(lease(), cancel.clone(), RoleLimits::default())?;
    let stream = component.stream_request(request("content-then-end"))?;
    let events: Vec<_> = tokio::time::timeout(Duration::from_secs(10), stream.collect()).await?;
    assert!(matches!(
        events.first(),
        Some(Ok(trogonai_harness_contracts::StreamEvent::Content(value))) if value == "offline reference"
    ));
    assert!(
        matches!(events.get(1), Some(Err(ProviderError::Malformed(message)))
            if message == "provider stream ended without terminal outcome"),
        "the bounded pipe's missing-terminal error must reach the public stream: {:?}",
        events.get(1)
    );
    assert_eq!(
        events.len(),
        2,
        "partial content must be followed by exactly one terminal error"
    );
    assert!(
        !cancel.is_cancelled(),
        "an unterminated stream must not become caller cancellation"
    );
    assert_eq!(component.active_invocations(), 0);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_guest_midstream_authorization_errors_remain_typed_and_terminal() -> anyhow::Result<()> {
    let component = provider(lease(), CancelToken::new(), RoleLimits::default())?;
    let mut stream = component.stream_request(request("item-error"))?;
    assert!(matches!(
        stream.next().await,
        Some(Ok(trogonai_harness_contracts::StreamEvent::Content(_)))
    ));
    let terminal = stream.next().await;
    assert!(
        matches!(&terminal, Some(Err(trogonai_harness_contracts::ProviderError::Unauthorized(value)))
        if value == "synthetic authorization failure"),
        "typed terminal failure required: {terminal:?}"
    );
    assert!(stream.next().await.is_none());
    assert_eq!(component.active_invocations(), 0);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_host_and_guest_cancellation_are_typed_and_release_the_same_call_owner() -> anyhow::Result<()> {
    for guest_cancels in [false, true] {
        let cancel = CancelToken::new();
        let component = provider(
            lease(),
            cancel.clone(),
            RoleLimits {
                timeout: Duration::from_secs(2),
                ..RoleLimits::default()
            },
        )?;
        let mut stream = component.stream_request(request(if guest_cancels {
            "cancel-after-content"
        } else {
            "content-then-wait"
        }))?;
        assert!(matches!(
            stream.next().await,
            Some(Ok(trogonai_harness_contracts::StreamEvent::Content(_)))
        ));
        if !guest_cancels {
            cancel.cancel();
        }
        let terminal = stream.next().await;
        assert!(
            matches!(
                &terminal,
                Some(Err(trogonai_harness_contracts::ProviderError::Cancelled))
            ),
            "same call cancellation must remain typed (guest={guest_cancels}): {terminal:?}"
        );
        assert!(stream.next().await.is_none());
        assert_eq!(component.active_invocations(), 0);
    }
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-reference role components"
)]
#[tokio::test]
async fn provider_batch_write_preserves_every_frame_under_single_frame_backpressure() -> anyhow::Result<()> {
    let component = provider(lease(), CancelToken::new(), RoleLimits::default())?;
    let mut stream = component.stream_request(request("batch"))?;
    for index in 0..32 {
        assert!(
            matches!(stream.next().await, Some(Ok(trogonai_harness_contracts::StreamEvent::Content(value)))
            if value == format!("frame-{index}")),
            "frame {index} must not be discarded"
        );
        tokio::task::yield_now().await;
    }
    assert!(matches!(
        stream.next().await,
        Some(Ok(trogonai_harness_contracts::StreamEvent::Finished(_)))
    ));
    assert!(stream.next().await.is_none());
    assert_eq!(component.active_invocations(), 0);
    Ok(())
}
