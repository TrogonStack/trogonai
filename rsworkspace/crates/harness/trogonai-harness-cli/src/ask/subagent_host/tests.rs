//! Unit tests for the `ask::subagent_host` module.

use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;

use futures_executor::block_on;
use trogonai_harness_host::memory::OfflineTransport;

use crate::ask::run::{AskContext, ProcessQueuedPromptError, ProcessQueuedPromptFn};
use crate::ask::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process, test_save_under_memory_home};

use super::*;
use trogonai_harness_gateway::capability_cache::CatalogCapabilities;
use trogonai_harness_gateway::model_catalog::CatalogEntry;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_subagent::LiveMetricsSnapshot;
use trogonai_harness_subagent::child_limit::ChildLimit;
use trogonai_harness_subagent::child_state::{Phase, WorkOutcome};
use trogonai_harness_subagent::command::{ConfigureCommand, ConfigureInput};
use trogonai_harness_subagent::command::{CreateCommand, CreateInput};
use trogonai_harness_subagent::command::{InspectCommand, InspectInput, InspectSection};
use trogonai_harness_subagent::command::{LifecycleCommand, LifecycleInput};
use trogonai_harness_subagent::command::{MessageCommand, MessageInput, MessageSendInput};
use trogonai_harness_subagent::lifecycle::LifecycleAction;
use trogonai_harness_subagent::lifecycle::Mode;
use trogonai_harness_subagent::operation::OutcomeCode;
use trogonai_harness_subagent::outcome::OutcomeReport;
use trogonai_harness_subagent::tool_host::managed::{ManagedObservation, complete_managed_result};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::recovery::ModelFailureDiagnostic;
use trogonai_harness_types::{ModelId, ProviderId};

fn with_persisted_ask_context<Body, Out>(body: Body) -> Out
where
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    test_save_under_memory_home(&mut deps);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    block_on(ctx.initialize_session_stores()).expect("session stores open");
    body(&mut ctx)
}

#[test]
fn try_install_subagent_host_opens_a_bundle_when_store_is_present() {
    with_persisted_ask_context(|ctx| {
        assert!(ctx.subagent_host.is_some(), "a host bundle was installed");
    });
}

#[test]
fn try_install_subagent_host_is_a_no_op_without_a_store() {
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let deps = test_prompt_run_deps_with_process(Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
        Box::pin(async { Ok(()) }) as Pin<Box<dyn std::future::Future<Output = Result<(), ProcessQueuedPromptError>>>>
    }));
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    assert!(ctx.store.is_none());
    try_install_subagent_host(&mut ctx);
    assert!(ctx.subagent_host.is_none());
}

fn inspect_command(child_id: &str) -> Command {
    Command::Inspect(
        InspectCommand::validated(InspectInput {
            id: Some(child_id.to_owned()),
            sections: vec![InspectSection::Status],
            ..InspectInput::default()
        })
        .expect("a valid inspect command"),
    )
}

#[test]
fn execute_inspect_missing_child_is_not_host_unavailable() {
    with_persisted_ask_context(|ctx| {
        let host = ctx.subagent_host.as_ref().expect("a host bundle was installed");
        let (outcome, _completion) = block_on(host.execute(
            ctx,
            &inspect_command("00000000-0000-4000-8000-000000000099"),
            &ToolCallId::new("call-4").expect("a tool call id"),
            None,
            None,
        ));
        let code = match &outcome.report {
            OutcomeReport::Refused { code, .. } => Some(code.as_str()),
            OutcomeReport::Reached { .. } => None,
        };
        assert_ne!(code, Some("host_unavailable"));
    });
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

/// Seeds `ctx`'s capability resolver with a known catalog, the way a
/// real gateway session's capability cache fills in once it has fetched
/// one.
fn adopt_catalog(ctx: &mut AskContext<'_, OfflineTransport>, ids: &[&str]) {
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
    let mut capabilities = CatalogCapabilities::new();
    capabilities.adopt(
        catalog,
        ProviderId::Gateway,
        trogonai_harness_auth::CatalogAccess::PublicOnly(
            trogonai_harness_auth::credentials::CatalogPublicOnly::NoCredential,
        ),
        &FixedClock::new(),
    );
    ctx.capability_resolver = Box::new(capabilities);
}

/// Exercises the production wiring installed in
/// [`SubagentHostBundle::execute_options`]: a model override that does
/// not match anything in the gateway's catalog is rejected before any
/// child, session or provider request is made, through the same
/// production `AskContext`/`SubagentHostBundle::new` construction a live
/// `trogonai-agent ask` run uses, not just the matching function in isolation.
#[test]
fn execute_create_command_rejects_an_unknown_model_override_before_any_child_is_created() {
    with_persisted_ask_context(|ctx| {
        adopt_catalog(ctx, &["anthropic/claude-fable-5.1", "openai/gpt-5.6-terra"]);
        let host = ctx.subagent_host.as_ref().expect("a host bundle was installed");
        let (outcome, completion) = block_on(host.execute(
            ctx,
            &create_command_with_model("review auth flow", "no-such-model"),
            &ToolCallId::new("call-create-unknown-model").expect("a tool call id"),
            None,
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
    });
}

/// The mirror image of the rejection test: an override that resolves
/// uniquely against the seeded catalog is accepted, through the same
/// production wiring.
#[test]
fn execute_create_command_accepts_an_exact_catalog_model_override() {
    with_persisted_ask_context(|ctx| {
        adopt_catalog(ctx, &["anthropic/claude-fable-5.1", "openai/gpt-5.6-terra"]);
        let host = ctx.subagent_host.as_ref().expect("a host bundle was installed");
        let (outcome, _completion) = block_on(host.execute(
            ctx,
            &create_command_with_model("review auth flow", "anthropic/claude-fable-5.1"),
            &ToolCallId::new("call-create-known-model").expect("a tool call id"),
            None,
            None,
        ));
        let code = match &outcome.report {
            OutcomeReport::Refused { code, .. } => Some(code.as_str()),
            OutcomeReport::Reached { .. } => None,
        };
        assert_ne!(code, Some("unknown_model"));
        assert_ne!(code, Some("ambiguous_model"));
    });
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
        } if code.as_str() == "invalid_json"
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
        } if code.as_str() == "invalid_envelope"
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
fn outcome_from_envelope_carries_the_failure_reason_into_the_rendered_json() {
    let outcome = outcome_from_envelope(
        "inv-reason",
        concat!(
            "{\"ok\":false,\"error_code\":\"child_failed\",\"retryable\":false,",
            "\"result\":\"Subagent failed: boom. Earlier tool calls may have ",
            "completed; their effects are not rolled back.\"}",
        ),
    );
    assert!(outcome.render().contains(
        "Subagent failed: boom. Earlier tool calls may have completed; \
their effects are not rolled back."
    ));
}

#[test]
fn a_failed_child_s_reason_survives_the_shipped_managed_execution_path_to_the_rendered_json() {
    // Not a hand-built envelope: this is the real `ManagedExecutionResult`
    // the shipped managed-execution path produces for a failed child, run
    // through `format_failed_result`/`terminal_result` unmodified, then
    // decoded the way a real subagent call's answer is.
    let encoded = complete_managed_result(
        &ManagedObservation {
            phase: Phase::Finished,
            outcome: Some(WorkOutcome::Failed),
            failure: Some(ModelFailureDiagnostic::new("SessionCommitFailed")),
            metrics: LiveMetricsSnapshot::default(),
        },
        None,
    );
    assert!(!encoded.success);

    let outcome = outcome_from_managed("inv-shipped", encoded);
    assert!(outcome.render().contains(
        "Subagent failed: SessionCommitFailed. Earlier tool calls may have completed; \
their effects are not rolled back."
    ));
}

#[test]
fn outcome_from_managed_omits_the_scheduler_envelope_on_both_arms() {
    // Counterfactual this guards against: a `.contains()` check on the failure sentence alone cannot tell a flat body from one wrapped in the scheduler-identity envelope, because `with_reason` writes the sentence into `requested` either way -- the sibling test above, `a_failed_child_s_reason_survives_the_shipped_managed_execution_path_to_the_rendered_json`, passes against both shapes and so cannot catch this.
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

#[test]
fn outcome_from_managed_distinguishes_a_ran_and_failed_child_from_a_body_that_never_reached_one() {
    // A substring check on the failure sentence cannot tell these two
    // shapes apart, because `Outcome::refused(...).with_reason(reason)`
    // (the pre-fix arm) writes that same sentence into `requested`
    // inside the scheduler envelope too. Only a parse of the final
    // model-facing JSON can show that a ran-and-failed child carries no
    // `status` field at all, while a body that never decoded into a
    // managed answer is still reported under `status: "rejected"`.

    // A child that actually ran, through the real shipped
    // managed-execution path, and reported failure.
    let ran_and_failed = complete_managed_result(
        &ManagedObservation {
            phase: Phase::Finished,
            outcome: Some(WorkOutcome::Failed),
            failure: Some(ModelFailureDiagnostic::new("SessionCommitFailed")),
            metrics: LiveMetricsSnapshot::default(),
        },
        None,
    );
    assert!(!ran_and_failed.success);

    let ran_json: serde_json::Value = serde_json::from_str(&outcome_from_managed("inv-ran", ran_and_failed).render())
        .expect("a ran-and-failed child's outcome renders valid JSON");

    assert_eq!(ran_json["ok"], serde_json::json!(false));
    assert_eq!(ran_json["error_code"], serde_json::json!("child_failed"));
    assert_eq!(
        ran_json["result"],
        serde_json::json!(
            "Subagent failed: SessionCommitFailed. Earlier tool calls may have \
completed; their effects are not rolled back."
        )
    );
    assert!(
        ran_json.get("status").is_none(),
        "a ran-and-failed child must not carry the rejected-admission envelope: {ran_json}"
    );

    // A body that never decoded into a managed answer at all is the one
    // case `outcome_from_managed` still refuses generically -- reported
    // under `status: "rejected"`, distinguishing it from the
    // ran-and-failed arm above.
    let never_reached_a_child = ManagedExecutionResult {
        success: false,
        body: "not json".to_owned(),
        final_status: None,
    };
    let rejected_json: serde_json::Value =
        serde_json::from_str(&outcome_from_managed("inv-malformed", never_reached_a_child).render())
            .expect("a malformed body still renders valid JSON");
    assert_eq!(rejected_json["status"], serde_json::json!("rejected"));
    assert_eq!(rejected_json["error_code"], serde_json::json!("invalid_json"));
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
fn inspect_reaches_the_child_store_without_a_turn_binding() {
    with_persisted_ask_context(|ctx| {
        let host = ctx.subagent_host.as_ref().expect("a host bundle was installed");
        let (outcome, _completion) = block_on(host.execute(
            ctx,
            &inspect_command("00000000-0000-4000-8000-000000000099"),
            &ToolCallId::new("call-6").expect("a tool call id"),
            None,
            None,
        ));
        let code = match &outcome.report {
            trogonai_harness_subagent::outcome::OutcomeReport::Refused { code, .. } => Some(code.as_str()),
            trogonai_harness_subagent::outcome::OutcomeReport::Reached { .. } => None,
        };
        assert_ne!(code, Some("host_unavailable"));
    });
}

#[test]
fn execute_message_send_is_not_host_unavailable() {
    fn message_send_command(child_id: &str, content: &str) -> Command {
        Command::Message(
            MessageCommand::validated(MessageInput {
                send: Some(MessageSendInput {
                    id: child_id.to_owned(),
                    content: content.to_owned(),
                }),
                ..MessageInput::default()
            })
            .expect("a valid message command"),
        )
    }

    with_persisted_ask_context(|ctx| {
        let host = ctx.subagent_host.as_ref().expect("a host bundle was installed");
        let (outcome, _completion) = block_on(host.execute(
            ctx,
            &message_send_command("00000000-0000-4000-8000-000000000099", "check auth"),
            &ToolCallId::new("call-message").expect("a tool call id"),
            None,
            None,
        ));
        let code = match &outcome.report {
            OutcomeReport::Refused { code, .. } => Some(code.as_str()),
            OutcomeReport::Reached { .. } => None,
        };
        assert_ne!(code, Some("host_unavailable"));
    });
}

#[test]
fn execute_configure_is_not_host_unavailable() {
    fn configure_command(child_id: &str) -> Command {
        Command::Configure(
            ConfigureCommand::validated(ConfigureInput {
                id: child_id.to_owned(),
                name: None,
                model: Some("openai/gpt-5".into()),
                effort: None,
                permission_mode: None,
                notifications: None,
            })
            .expect("a valid configure command"),
        )
    }

    with_persisted_ask_context(|ctx| {
        let host = ctx.subagent_host.as_ref().expect("a host bundle was installed");
        let (outcome, _completion) = block_on(host.execute(
            ctx,
            &configure_command("00000000-0000-4000-8000-000000000099"),
            &ToolCallId::new("call-configure").expect("a tool call id"),
            None,
            None,
        ));
        let code = match &outcome.report {
            OutcomeReport::Refused { code, .. } => Some(code.as_str()),
            OutcomeReport::Reached { .. } => None,
        };
        assert_ne!(code, Some("host_unavailable"));
    });
}

#[test]
fn execute_lifecycle_resume_is_not_host_unavailable() {
    fn lifecycle_resume_command(child_id: &str) -> Command {
        Command::Lifecycle(
            LifecycleCommand::validated(LifecycleInput {
                id: child_id.to_owned(),
                action: LifecycleAction::Resume,
            })
            .expect("a valid lifecycle command"),
        )
    }

    with_persisted_ask_context(|ctx| {
        let host = ctx.subagent_host.as_ref().expect("a host bundle was installed");
        let (outcome, _completion) = block_on(host.execute(
            ctx,
            &lifecycle_resume_command("00000000-0000-4000-8000-000000000099"),
            &ToolCallId::new("call-resume").expect("a tool call id"),
            None,
            None,
        ));
        let code = match &outcome.report {
            OutcomeReport::Refused { code, .. } => Some(code.as_str()),
            OutcomeReport::Reached { .. } => None,
        };
        assert_ne!(code, Some("host_unavailable"));
    });
}

#[test]
fn execute_lifecycle_close_is_not_host_unavailable() {
    fn lifecycle_close_command(child_id: &str) -> Command {
        Command::Lifecycle(
            LifecycleCommand::validated(LifecycleInput {
                id: child_id.to_owned(),
                action: LifecycleAction::Close,
            })
            .expect("a valid lifecycle command"),
        )
    }

    with_persisted_ask_context(|ctx| {
        let host = ctx.subagent_host.as_ref().expect("a host bundle was installed");
        let (outcome, _completion) = block_on(host.execute(
            ctx,
            &lifecycle_close_command("00000000-0000-4000-8000-000000000099"),
            &ToolCallId::new("call-close").expect("a tool call id"),
            None,
            None,
        ));
        let code = match &outcome.report {
            OutcomeReport::Refused { code, .. } => Some(code.as_str()),
            OutcomeReport::Reached { .. } => None,
        };
        assert_ne!(code, Some("host_unavailable"));
    });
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
fn outcome_from_envelope_reaches_even_when_child_id_is_omitted() {
    let outcome = outcome_from_envelope("inv-8", r#"{"ok":true}"#);
    assert!(outcome.child_id.is_none());
    assert!(matches!(
        outcome.report,
        trogonai_harness_subagent::outcome::OutcomeReport::Reached { .. }
    ));
}
