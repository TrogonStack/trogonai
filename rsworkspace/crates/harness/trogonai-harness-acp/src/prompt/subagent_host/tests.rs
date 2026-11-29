use crate::fixture::{Collected, active_session, server_state_writing};
use trogonai_harness_subagent::command::{CreateCommand, CreateInput};
use trogonai_harness_subagent::lifecycle::Mode;

use crate::prompt::subagent_test_support::{
    MISSING_CHILD, bound_provider_state, configure_command, inspect_command, lifecycle_close_command,
    lifecycle_reopen_command, lifecycle_resume_command, message_send_command, milestone_command,
    prompt_handles_with_subagent_store, relationship_detach_command,
};

use super::*;
use crate::prompt::subagent_test_support::{
    bound_shared_turn_state_over, message_tool_call, request_message_tool_call,
};
use futures_executor::block_on;
use trogonai_harness_agent::parallel_execution::{ParallelGroupRunner, run_parallel_read_only_calls};
use trogonai_harness_gateway::model_catalog::CatalogEntry;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::memory::RequestGate;
use trogonai_harness_host::memory::{GatedTransport, ScriptedReply, ScriptedTransport};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_subagent::child_limit::ChildLimit;
use trogonai_harness_subagent::model_contract::{MessageInput, RequestInput, validate_request};
use trogonai_harness_subagent::operation::OutcomeCode;
use trogonai_harness_subagent::outcome::OutcomeReport;
use trogonai_harness_telemetry::{CapturingTelemetrySink, SpanContext, TelemetryRecord};
use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::{ModelId, ProviderId};

#[derive(Debug)]
struct ForwardingFactory {
    session: SessionId,
    store: SessionStore,
}
impl crate::subagent_backend::SubagentBackendFactory for ForwardingFactory {
    fn issue(&self, session: &SessionId) -> Option<Rc<dyn SubagentBackendFamily>> {
        (session == &self.session).then(|| Rc::new(NativeFamily(self.store.clone())) as Rc<dyn SubagentBackendFamily>)
    }
}

#[test]
fn injected_family_dispatches_real_child_without_connection_store() {
    let script = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200).body(CHILD_DONE_TURN.as_bytes())));
    let mut handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store_over(
        script.clone(),
        Collected::default(),
    );
    handles.workspace_root = Some(trogonai_harness_workspace::root::WorkspaceRoot::new("/work/project").unwrap());
    let provider = Arc::clone(&handles.subagent_provider);
    Rc::get_mut(&mut handles.host).unwrap().entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    {
        let mut connection = handles.connection.borrow_mut();
        let store = connection.subagent_store.take().unwrap();
        connection.subagent_backend_factory = Some(Rc::new(ForwardingFactory {
            session: handles.session.session_id.clone(),
            store,
        }));
    }
    let active = crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, Some(&provider)).unwrap();
    assert!(
        active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "subagent")
    );
    Rc::get_mut(&mut handles.cfg).unwrap().tool_registry = active.registry;
    let (_turn, shared, bundle, _provider) = bound_shared_turn_state_over(handles);
    assert!(bundle.is_some());
    let grants = SessionGrants::new();
    let runner = ParallelGroupRunner {
        executor: &shared,
        turn: trogonai_harness_types::TurnId::new(1),
        root_user_intent_context: "",
        current_turn_messages: &[],
        session_grants: &grants,
        advertised_dynamic_tool_names: &[],
        advertised_mcp_bindings: &[],
        max_tool_result_bytes: 8192,
        classification_complete: &[],
        telemetry: None,
    };
    let results = futures_executor::block_on(run_parallel_read_only_calls(
        &[request_message_tool_call("auditor", "audit storage", "call-injected")],
        &runner,
        None,
        None,
    ));
    assert_eq!(script.sent().len(), 1, "{results:?}");
    script.assert_consumed();
}

#[test]
fn factory_refusal_does_not_fall_back_to_native_store() {
    let handles = prompt_handles_with_subagent_store();
    let store = handles.connection.borrow().subagent_store.clone().unwrap();
    handles.connection.borrow_mut().subagent_backend_factory = Some(Rc::new(ForwardingFactory {
        session: SessionId::new(MISSING_CHILD).unwrap(),
        store,
    }));
    assert!(try_install_subagent_host(&handles).is_none());
}

#[test]
fn try_install_subagent_host_opens_a_bundle_when_store_is_present() {
    let handles = prompt_handles_with_subagent_store();
    assert!(
        try_install_subagent_host(&handles).is_some(),
        "a child store installs a host bundle"
    );
}

#[test]
fn try_install_subagent_host_is_a_no_op_without_a_store() {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    assert!(
        try_install_subagent_host(&handles).is_none(),
        "no store means no host bundle"
    );
}

#[test]
fn execute_inspect_missing_child_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &inspect_command(MISSING_CHILD),
        &ToolCallId::new("call-4").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

fn create_command(task: &str) -> Command {
    Command::Create(
        CreateCommand::validated(CreateInput {
            name: Some("reviewer".into()),
            mode: Some(Mode::Persistent),
            prompt: Some(task.into()),
            ..CreateInput::default()
        })
        .expect("a valid create command"),
    )
}

#[test]
fn execute_create_command_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &create_command("review auth flow"),
        &ToolCallId::new("call-create").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

fn hooked_host() -> (
    Collected,
    AcpContext<trogonai_harness_host::memory::OfflineTransport>,
    Rc<SubagentHostBundle<trogonai_harness_host::memory::OfflineTransport>>,
) {
    let sink = Collected::default();
    let handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store_over(
        trogonai_harness_host::memory::OfflineTransport,
        sink.clone(),
    );
    let (ctx, bundle) = hook_handles(handles);
    (sink, ctx, bundle)
}

fn scripted_host_over<Transport: HttpTransport + Clone + 'static>(
    transport: Transport,
) -> (Collected, AcpContext<Transport>, Rc<SubagentHostBundle<Transport>>) {
    let sink = Collected::default();
    let mut handles =
        crate::prompt::subagent_test_support::prompt_handles_with_subagent_tool_over(transport, sink.clone());
    handles.workspace_root =
        Some(trogonai_harness_workspace::root::WorkspaceRoot::new("/work/project").expect("valid workspace root"));
    Rc::get_mut(&mut handles.host).expect("an unshared host").entropy =
        Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    let (ctx, bundle) = hook_handles(handles);
    (sink, ctx, bundle)
}

fn hook_handles<Transport: HttpTransport + Clone + 'static>(
    mut handles: PromptHandles<Transport>,
) -> (AcpContext<Transport>, Rc<SubagentHostBundle<Transport>>) {
    install_hooks(&mut handles);
    let bundle = try_install_subagent_host(&handles).expect("a host bundle was installed");
    let ctx = crate::prompt::subagent_test_support::turn_ctx(handles);
    (ctx, bundle)
}

fn install_hooks<Transport>(handles: &mut PromptHandles<Transport>) {
    let mut subscription = crate::hooks::HookSubscription::default();
    subscription.stage(
        crate::hooks::HookOptions::from_params(Some(&serde_json::json!({"_meta": {"trogonai": {"hooks": {}}}})))
            .expect("well formed options"),
    );
    subscription.commit();
    handles.hooks = subscription.publisher(&handles.writer);
    handles.observation = subscription.observer(&handles.writer, None);
    handles.connection.borrow_mut().workspace_root =
        Some(trogonai_harness_workspace::root::WorkspaceRoot::new("/work/project").expect("valid workspace root"));
}

fn delegation_phases(sink: &Collected) -> Vec<serde_json::Value> {
    sink.frames()
        .iter()
        .map(|frame| serde_json::from_str::<serde_json::Value>(frame).expect("a frame"))
        .filter(|frame| frame["method"] == crate::wire::HOOK_METHOD)
        .map(|frame| frame["params"].clone())
        .filter(|event| event["type"] == "delegation")
        .collect()
}

fn phase_names(delegation: &[serde_json::Value]) -> Vec<&str> {
    delegation
        .iter()
        .map(|event| event["phase"].as_str().expect("a phase"))
        .collect()
}

#[test]
fn a_delegated_child_is_reported_with_its_session_and_work() {
    let (sink, ctx, bundle) = hooked_host();
    let _ = block_on(bundle.execute(
        ctx.detached(),
        &create_command_with_model("review auth flow", "rust-model"),
        &ToolCallId::new("call-create").expect("a tool call id"),
        None,
    ));

    let delegation = delegation_phases(&sink);
    assert_eq!(phase_names(&delegation), ["dispatched", "failed"], "{delegation:?}");
    for event in &delegation {
        assert_eq!(event["callId"], "call-create");
        assert!(event["childSessionId"].is_string(), "{event}");
        assert!(event["workId"].is_string(), "{event}");
        assert_eq!(event["workId"], event["operationId"]);
    }
}

#[test]
fn a_call_answered_from_finished_work_is_reported_as_replayed() {
    let (sink, ctx, bundle) = hooked_host();
    let command = create_command_with_model("review auth flow", "rust-model");
    let call = ToolCallId::new("call-create").expect("a tool call id");
    let _ = block_on(bundle.execute(ctx.detached(), &command, &call, None));
    let _ = block_on(bundle.execute(ctx.detached(), &command, &call, None));

    let delegation = delegation_phases(&sink);
    assert_eq!(
        phase_names(&delegation),
        ["dispatched", "failed", "replayed"],
        "{delegation:?}"
    );
    assert_eq!(delegation[2]["childSessionId"], delegation[0]["childSessionId"]);
    assert_eq!(delegation[2]["callId"], "call-create");
}

fn create_command_with_model(task: &str, model: &str) -> Command {
    Command::Create(
        CreateCommand::validated(CreateInput {
            name: Some("reviewer".into()),
            mode: Some(Mode::OneOff),
            prompt: Some(task.into()),
            model: Some(model.into()),
            ..CreateInput::default()
        })
        .expect("a valid create command"),
    )
}

/// Seeds `ctx`'s connection with a known catalog, the way a real
/// gateway session's capability cache fills in once it has fetched one.
fn adopt_catalog(
    ctx: &Rc<std::cell::RefCell<AcpContext<trogonai_harness_host::memory::OfflineTransport>>>,
    ids: &[&str],
) {
    let catalog = ids
        .iter()
        .map(|id| CatalogEntry {
            name: None,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            id: ModelId::new(*id).expect("a model id"),
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: false,
            reasoning_efforts: Vec::new(),
            supports_fast_mode: false,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 0,
            max_tokens: 0,
            web_search_price: None,
        })
        .collect();
    let clock = FixedClock::new();
    ctx.borrow()
        .handles()
        .connection
        .borrow_mut()
        .capability_resolver
        .adopt(
            catalog,
            ProviderId::Gateway,
            trogonai_harness_auth::CatalogAccess::PublicOnly(
                trogonai_harness_auth::credentials::CatalogPublicOnly::NoCredential,
            ),
            &clock,
        );
}

/// Exercises the production wiring installed in
/// [`SubagentHostBundle::execute_options`]: a model override that does
/// not match anything in the gateway's catalog is rejected before any
/// child, session or provider request is made, through the same
/// `SubagentHostBundle::new`/`try_install_subagent_host` construction a
/// live ACP session uses, not just the matching function in isolation.
#[test]
fn execute_create_command_rejects_an_unknown_model_override_before_any_child_is_created() {
    let (ctx, host, _provider) = bound_provider_state();
    adopt_catalog(&ctx, &["anthropic/claude-fable-5.1", "openai/gpt-5.6-terra"]);
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &create_command_with_model("review auth flow", "no-such-model"),
        &ToolCallId::new("call-create-unknown-model").expect("a tool call id"),
        None,
    ));
    match &outcome.report {
        OutcomeReport::Refused { code, .. } => {
            assert_eq!(code.as_str(), "unknown_model");
        }
        OutcomeReport::Reached { .. } => panic!("expected the override to be rejected"),
    }
    assert!(outcome.child_id.is_none(), "no child was created");
    assert!(completion.is_none(), "no child status was reached");
}

/// The mirror image of the rejection test: an override that resolves
/// uniquely against the seeded catalog is accepted, through the same
/// production wiring.
#[test]
fn execute_create_command_accepts_an_exact_catalog_model_override() {
    let (ctx, host, _provider) = bound_provider_state();
    adopt_catalog(&ctx, &["anthropic/claude-fable-5.1", "openai/gpt-5.6-terra"]);
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &create_command_with_model("review auth flow", "anthropic/claude-fable-5.1"),
        &ToolCallId::new("call-create-known-model").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("unknown_model"));
    assert_ne!(code, Some("ambiguous_model"));
}

#[test]
fn execute_message_send_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &message_send_command(MISSING_CHILD, "check auth"),
        &ToolCallId::new("call-message").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn execute_configure_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &configure_command(MISSING_CHILD),
        &ToolCallId::new("call-configure").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn execute_lifecycle_resume_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &lifecycle_resume_command(MISSING_CHILD),
        &ToolCallId::new("call-resume").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn execute_lifecycle_close_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &lifecycle_close_command(MISSING_CHILD),
        &ToolCallId::new("call-close").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn execute_lifecycle_reopen_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &lifecycle_reopen_command(MISSING_CHILD),
        &ToolCallId::new("call-reopen").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn execute_relationship_detach_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &relationship_detach_command(MISSING_CHILD),
        &ToolCallId::new("call-detach").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn execute_milestone_message_is_not_host_unavailable() {
    let (ctx, host, _provider) = bound_provider_state();
    let bundle = host.as_deref().expect("a host bundle was installed");
    let (outcome, _completion) = block_on(bundle.execute(
        ctx.borrow().detached(),
        &milestone_command("auth reviewed"),
        &ToolCallId::new("call-milestone").expect("a tool call id"),
        None,
    ));
    let code = match &outcome.report {
        OutcomeReport::Refused { code, .. } => Some(code.as_str()),
        OutcomeReport::Reached { .. } => None,
    };
    assert_ne!(code, Some("host_unavailable"));
}

#[test]
fn outcome_from_envelope_defaults_failed_codes_to_host_failure() {
    let outcome = outcome_from_envelope("inv-6", r#"{"ok":false}"#);
    assert!(matches!(
        outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Refused {
            code,
            retryable: false,
            ..
        } if code.as_str() == "host_failure"
    ));
}

#[test]
fn a_managed_child_limit_refusal_reaches_the_model_as_not_retryable_with_its_guidance() {
    for limit in ChildLimit::ALL {
        let outcome = outcome_from_managed(
            "inv-limit",
            trogonai_harness_subagent::tool_host::managed::managed_error_result(limit.code()),
        );
        assert!(matches!(
            &outcome.report,
            trogonai_harness_subagent::outcome::OutcomeReport::Refused {
                code,
                retryable: false,
                ..
            } if code.as_str() == limit.code()
        ));
        assert!(outcome.render().contains(limit.guidance()));
    }
}

#[test]
fn an_ordinary_running_cap_refusal_keeps_its_guidance_through_the_envelope() {
    let envelope = trogonai_harness_subagent::tool_host::limit_refusal(
        &trogonai_harness_subagent::name::OperationId::new("inv-cap").expect("an id"),
        None,
        ChildLimit::RunningChildren,
        1 << 16,
    );
    let outcome = outcome_from_envelope("inv-cap", &envelope);
    assert!(matches!(
        &outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Refused {
            code,
            retryable: false,
            ..
        } if code.as_str() == "too_many_running_children"
    ));
    assert!(outcome.render().contains(ChildLimit::RunningChildren.guidance()));
}

#[test]
fn outcome_from_envelope_honors_explicit_retryable_refusals() {
    let outcome = outcome_from_envelope("inv-7", r#"{"ok":false,"error_code":"child_busy","retryable":true}"#);
    assert!(matches!(
        outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Refused {
            code,
            retryable: true,
            ..
        } if code.as_str() == "child_busy"
    ));
}

#[test]
fn outcome_from_envelope_reaches_even_when_child_id_is_omitted() {
    let outcome = outcome_from_envelope("inv-8", r#"{"ok":true}"#);
    assert!(outcome.child_id.is_none());
    assert!(matches!(
        outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Reached { .. }
    ));
}

#[test]
fn outcome_from_envelope_honors_retryable_success_envelopes() {
    let outcome = outcome_from_envelope("inv-9", r#"{"ok":true,"retryable":true}"#);
    assert!(matches!(
        outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Reached { .. }
    ));
}

#[test]
fn outcome_from_envelope_refuses_malformed_json() {
    let outcome = outcome_from_envelope("inv-1", "{not json");
    assert!(matches!(
        outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Refused {
            code,
            retryable: true,
            ..
        } if code.as_str() == "host_failure"
    ));
}

#[test]
fn outcome_from_envelope_refuses_when_ok_is_missing() {
    let outcome = outcome_from_envelope("inv-2", r#"{"child_id":"x"}"#);
    assert!(matches!(
        outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Refused {
            code,
            retryable: true,
            ..
        } if code.as_str() == "host_failure"
    ));
}

#[test]
fn outcome_from_envelope_maps_error_codes_from_failed_envelopes() {
    let outcome = outcome_from_envelope(
        "inv-3",
        r#"{"ok":false,"error_code":"child_missing","retryable":false}"#,
    );
    assert!(matches!(
        outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Refused {
            code,
            retryable: false,
            ..
        } if code.as_str() == "child_missing"
    ));
}

#[test]
fn outcome_from_envelope_reaches_with_child_id_and_operation_id() {
    let envelope = r#"{"ok":true,"child_id":"00000000-0000-4000-8000-000000000002","operation_id":"op-1"}"#;
    let outcome = outcome_from_envelope("inv-4", envelope);
    assert_eq!(
        outcome.child_id,
        Some(SessionId::new("00000000-0000-4000-8000-000000000002").expect("a session id"))
    );
    assert_eq!(outcome.operation_id.as_str(), "op-1");
    assert!(matches!(
        outcome.report,
        OutcomeReport::Reached {
            status: trogonai_harness_subagent::outcome::OutcomeStatus::Reached(OutcomeCode::Created),
            ..
        }
    ));
}

#[test]
fn outcome_from_envelope_falls_back_to_invocation_operation_id() {
    let outcome = outcome_from_envelope("inv-5", r#"{"ok":true}"#);
    assert_eq!(
        outcome.operation_id.as_str(),
        OperationId::for_invocation("inv-5").as_str()
    );
}

#[test]
fn outcome_from_managed_omits_the_scheduler_envelope_on_both_arms() {
    // Counterfactual this guards against: a `.contains()` check on the failure sentence
    // alone cannot tell a flat body from one wrapped in the scheduler-identity envelope,
    // because `with_reason` writes the sentence into `requested` either way.
    let envelope_keys = ["retryable", "requested", "cursor", "operation_id", "child_id", "status"];

    let ok = outcome_from_managed(
        "inv-ok",
        ManagedExecutionResult {
            success: true,
            body: r#"{"ok":true,"result":"review complete","error_code":null}"#.to_owned(),
            final_status: None,
        },
    )
    .render();
    assert!(ok.contains(r#""result":"review complete""#));
    for key in envelope_keys {
        assert!(!ok.contains(key), "success arm carries {key}: {ok}");
    }

    let failed = outcome_from_managed(
        "inv-failed",
        ManagedExecutionResult {
            success: false,
            body: concat!(
                r#"{"ok":false,"result":"Subagent failed: boom. Earlier tool calls "#,
                r#"may have completed; their effects are not rolled back.","#,
                r#""error_code":"child_failed"}"#,
            )
            .to_owned(),
            final_status: None,
        },
    )
    .render();
    assert!(failed.contains("Subagent failed: boom."));
    for key in envelope_keys {
        assert!(!failed.contains(key), "failure arm carries {key}: {failed}");
    }
}

const CHILD_DONE_TURN: &str = concat!(
    "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\n",
    "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    "data: [DONE]\n\n",
);

const STEERING_TEXT: &str = "also check the retry path";

fn agent_message(agent: &str, message: &str) -> ModelRequest {
    validate_request(RequestInput::Message(MessageInput {
        agent: agent.to_owned(),
        instructions: None,
        message: message.to_owned(),
        model: None,
        effort: None,
    }))
    .expect("a valid message request")
}

fn gated_script(
    gate: &Arc<trogonai_harness_host::memory::RequestGate>,
    replies: usize,
) -> (
    Arc<trogonai_harness_host::memory::ScriptedTransport>,
    trogonai_harness_host::memory::GatedTransport<Arc<trogonai_harness_host::memory::ScriptedTransport>>,
) {
    let script = Arc::new((0..replies).fold(ScriptedTransport::new(), |script, _| {
        script.answering(ScriptedReply::new(200).body(CHILD_DONE_TURN.as_bytes()))
    }));
    (Arc::clone(&script), GatedTransport::new(script, Arc::clone(gate)))
}

/// Drives `call` until the gate parks a request, without sleeping or polling on time.
async fn until_parked<F: std::future::Future + Unpin>(call: &mut F, gate: &trogonai_harness_host::memory::RequestGate)
where
    F::Output: std::fmt::Debug,
{
    std::future::poll_fn(|context| {
        if gate.held() > 0 {
            return std::task::Poll::Ready(());
        }
        match std::pin::Pin::new(&mut *call).poll(context) {
            std::task::Poll::Ready(done) => {
                panic!("the child finished before its request parked: {done:?}")
            }
            std::task::Poll::Pending if gate.held() > 0 => std::task::Poll::Ready(()),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    })
    .await;
}

fn requests_mentioning(script: &trogonai_harness_host::memory::ScriptedTransport, text: &str) -> usize {
    script
        .sent()
        .iter()
        .filter(|request| {
            request
                .body
                .as_ref()
                .is_some_and(|body| body.windows(text.len()).any(|w| w == text.as_bytes()))
        })
        .count()
}

#[test]
fn a_message_to_a_running_child_reaches_its_next_model_request() {
    let gate = RequestGate::holding("audit storage");
    let (script, transport) = gated_script(&gate, 2);
    let (sink, ctx, bundle) = scripted_host_over(transport);
    let first_call = ToolCallId::new("call-first").expect("a tool call id");
    let steer_call = ToolCallId::new("call-steer").expect("a tool call id");

    let first = agent_message("auditor", "audit storage");
    let mut running = Box::pin(bundle.execute_managed_request(ctx.detached(), &first, &first_call, None));

    let steer_outcome = block_on(async {
        until_parked(&mut running, &gate).await;
        assert_eq!(requests_mentioning(&script, STEERING_TEXT), 0);
        let (steer_outcome, _) = bundle
            .execute_managed_request(
                ctx.detached(),
                &agent_message("auditor", STEERING_TEXT),
                &steer_call,
                None,
            )
            .await;
        steer_outcome
    });

    let OutcomeReport::Reached { .. } = &steer_outcome.report else {
        panic!("the steering call was refused: {steer_outcome:?}");
    };
    let queued: Vec<_> = delegation_phases(&sink)
        .into_iter()
        .filter(|event| event["callId"] == "call-steer")
        .collect();
    assert_eq!(phase_names(&queued), ["feedback_queued"], "{queued:?}");
    assert_eq!(queued[0]["workId"], delegation_phases(&sink)[0]["workId"]);

    gate.open();
    let (first_outcome, _) = block_on(running);
    assert!(
        matches!(first_outcome.report, OutcomeReport::Reached { .. }),
        "{first_outcome:?}"
    );
    assert_eq!(script.sent().len(), 2, "the turn made a second model request");
    assert_eq!(
        requests_mentioning(&script, STEERING_TEXT),
        1,
        "only the request after the boundary carries the steering text"
    );
    script.assert_consumed();

    let updates = bundle.cell.borrow_dependent().prepare_yielded(8192);
    assert!(updates.iter().any(|item| item.body.contains("applied")), "{updates:?}");
}

#[test]
fn a_parent_message_call_steers_a_running_managed_child() {
    let gate = RequestGate::holding("audit storage");
    let (script, transport) = gated_script(&gate, 2);
    let sink = Collected::default();
    let mut handles =
        crate::prompt::subagent_test_support::prompt_handles_with_subagent_tool_over(transport, sink.clone());
    handles.workspace_root =
        Some(trogonai_harness_workspace::root::WorkspaceRoot::new("/work/project").expect("valid workspace root"));
    Rc::get_mut(&mut handles.host).expect("an unshared host").entropy =
        Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    install_hooks(&mut handles);
    let cancel = handles.session.cancel_token.clone();
    let (turn, shared, bundle, _provider) = bound_shared_turn_state_over(handles);
    let bundle = bundle.expect("a host bundle was installed");
    let first_call = ToolCallId::new("call-first").expect("a tool call id");
    let first = agent_message("auditor", "audit storage");
    let ctx = turn.borrow().detached();
    let mut running = Box::pin(bundle.execute_managed_request(ctx, &first, &first_call, None));

    let session_grants = SessionGrants::new();
    let runner = ParallelGroupRunner {
        executor: &shared,
        turn: trogonai_harness_types::TurnId::new(1),
        root_user_intent_context: "",
        current_turn_messages: &[],
        session_grants: &session_grants,
        advertised_dynamic_tool_names: &[],
        advertised_mcp_bindings: &[],
        max_tool_result_bytes: 8192,
        classification_complete: &[],
        telemetry: None,
    };
    let steered = futures_executor::block_on(async {
        until_parked(&mut running, &gate).await;
        assert_eq!(requests_mentioning(&script, STEERING_TEXT), 0);
        let child = delegation_phases(&sink)[0]["childSessionId"]
            .as_str()
            .expect("the child session id")
            .to_owned();
        let calls = [message_tool_call(&child, STEERING_TEXT, "call-steer")];
        run_parallel_read_only_calls(&calls, &runner, Some(&cancel), None).await
    });
    drop(steered);

    let phases = delegation_phases(&sink);
    let queued: Vec<_> = phases.iter().filter(|event| event["callId"] == "call-steer").collect();
    assert_eq!(queued.len(), 1, "{phases:?}");
    assert_eq!(queued[0]["phase"], "feedback_queued");
    assert_eq!(queued[0]["workId"], phases[0]["workId"]);

    gate.open();
    let (first_outcome, _) = futures_executor::block_on(running);
    assert!(
        matches!(first_outcome.report, OutcomeReport::Reached { .. }),
        "{first_outcome:?}"
    );
    assert_eq!(script.sent().len(), 2, "the child made a second request");
    assert_eq!(requests_mentioning(&script, STEERING_TEXT), 1);
    script.assert_consumed();
}

struct OpenGateAfter<'a> {
    gate: &'a trogonai_harness_host::memory::RequestGate,
    call: &'static str,
}

impl trogonai_harness_agent::parallel_execution::ParallelAttemptObserver for OpenGateAfter<'_> {
    fn observe(
        &self,
        call: &trogonai_harness_types::ToolCall,
        _attempt: &trogonai_harness_agent::parallel_execution::ParallelToolAttempt,
        _index: usize,
    ) {
        if call.id.as_str() == self.call {
            self.gate.open();
        }
    }
}

#[test]
fn a_parent_request_message_creates_a_child_and_a_second_one_steers_it() {
    let gate = RequestGate::holding("audit storage");
    let (script, transport) = gated_script(&gate, 2);
    let sink = Collected::default();
    let mut handles =
        crate::prompt::subagent_test_support::prompt_handles_with_subagent_tool_over(transport, sink.clone());
    handles.workspace_root =
        Some(trogonai_harness_workspace::root::WorkspaceRoot::new("/work/project").expect("valid workspace root"));
    Rc::get_mut(&mut handles.host).expect("an unshared host").entropy =
        Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    install_hooks(&mut handles);
    let cancel = handles.session.cancel_token.clone();
    let (_turn, shared, _bundle, _provider) = bound_shared_turn_state_over(handles);

    let calls = [
        request_message_tool_call("auditor", "audit storage", "call-first"),
        request_message_tool_call("auditor", STEERING_TEXT, "call-steer"),
    ];
    let session_grants = SessionGrants::new();
    let runner = ParallelGroupRunner {
        executor: &shared,
        turn: trogonai_harness_types::TurnId::new(1),
        root_user_intent_context: "",
        current_turn_messages: &[],
        session_grants: &session_grants,
        advertised_dynamic_tool_names: &[],
        advertised_mcp_bindings: &[],
        max_tool_result_bytes: 8192,
        classification_complete: &[],
        telemetry: None,
    };
    let observer = OpenGateAfter {
        gate: &gate,
        call: "call-steer",
    };

    let _run = futures_executor::block_on(run_parallel_read_only_calls(
        &calls,
        &runner,
        Some(&cancel),
        Some(&observer),
    ));

    let phases = delegation_phases(&sink);
    let steered: Vec<_> = phases.iter().filter(|event| event["callId"] == "call-steer").collect();
    assert_eq!(steered.len(), 1, "{phases:?}");
    assert_eq!(steered[0]["phase"], "feedback_queued");
    assert_eq!(steered[0]["workId"], phases[0]["workId"]);
    assert_eq!(phases[0]["callId"], "call-first");
    assert_eq!(script.sent().len(), 2, "the child made a second request");
    assert_eq!(requests_mentioning(&script, STEERING_TEXT), 1);
    script.assert_consumed();
}

/// A host whose child runs answer once, reporting into `telemetry`.
fn reporting_host(
    telemetry: &Arc<trogonai_harness_telemetry::CapturingTelemetrySink>,
) -> (
    AcpContext<Arc<trogonai_harness_host::memory::ScriptedTransport>>,
    Rc<SubagentHostBundle<Arc<trogonai_harness_host::memory::ScriptedTransport>>>,
) {
    let script = Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200).body(CHILD_DONE_TURN.as_bytes())));
    let mut handles =
        crate::prompt::subagent_test_support::prompt_handles_with_subagent_tool_over(script, Collected::default());
    handles.workspace_root =
        Some(trogonai_harness_workspace::root::WorkspaceRoot::new("/work/project").expect("valid workspace root"));
    let host = Rc::get_mut(&mut handles.host).expect("an unshared host");
    host.entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    host.telemetry = Some(telemetry.clone());
    hook_handles(handles)
}

#[test]
fn a_child_started_by_a_traced_call_reports_its_turn_under_that_call() {
    let telemetry = Arc::new(CapturingTelemetrySink::new());
    let (ctx, bundle) = reporting_host(&telemetry);
    let spawning_call =
        SpanContext::from_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").expect("a valid span");

    let (outcome, _) = futures_executor::block_on(bundle.execute_managed_request(
        ctx.detached().with_delegating_span(Some(spawning_call)),
        &agent_message("auditor", "audit storage"),
        &ToolCallId::new("call-spawn").expect("a tool call id"),
        None,
    ));

    assert!(matches!(outcome.report, OutcomeReport::Reached { .. }), "{outcome:?}");
    let records = telemetry.records();
    let started: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            TelemetryRecord::TurnStarted(started) => Some(started),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1, "{records:#?}");
    assert_eq!(started[0].span.context.trace_id, spawning_call.trace_id);
    assert_eq!(started[0].span.parent, Some(spawning_call.span_id));
    assert!(started[0].scope.subagent.is_some());
    assert!(records.iter().any(|record| matches!(
        record,
        TelemetryRecord::ModelCall(call) if call.span.context.trace_id == spawning_call.trace_id
    )));
}

#[test]
fn a_child_started_by_an_untraced_call_reports_nothing() {
    let telemetry = Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());
    let (ctx, bundle) = reporting_host(&telemetry);

    let _ = futures_executor::block_on(bundle.execute_managed_request(
        ctx.detached(),
        &agent_message("auditor", "audit storage"),
        &ToolCallId::new("call-spawn").expect("a tool call id"),
        None,
    ));

    assert!(telemetry.records().is_empty());
}
