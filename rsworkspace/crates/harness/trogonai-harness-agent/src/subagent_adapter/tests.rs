use std::num::{NonZeroU64, NonZeroUsize};

use super::*;
use futures_executor::block_on;
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_permissions::SessionGrant;
use trogonai_harness_session::TurnAuthority;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{ProviderAttempts, RecoveryCheckpointDisposition, RecoveryToolState};
use trogonai_harness_subagent::admission::AdmissionInput;
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_tooling::OutputLimit;
use trogonai_harness_types::ProviderId;
use trogonai_harness_types::config::{EffortName, ReasoningEffort};
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::lifecycle_id::TurnId;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ExecutionMemory, ModelId, ModelRecoveryAction, ModelRecoveryCause, SessionId, UserTurn};

use trogonai_harness_contracts::PermissionTarget;
use trogonai_harness_contracts::ToolRisk;
use trogonai_harness_mcp::access_policy::{ServerIdentity, ToolIdentity};
use trogonai_harness_mcp::contract::{ConfigScope, ConfigSource};

fn view_of_one_server() -> View {
    View {
        runtime_generation: 1,
        owner_id: "child".to_owned(),
        parent_id: "parent".to_owned(),
        features_visible: false,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: "chrome-devtools".to_owned(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 2,
            auth_generation: 3,
        }],
        tools: vec![
            ToolIdentity {
                name: "mcp_chrome_one".to_owned(),
                server_name: "chrome-devtools".to_owned(),
            },
            ToolIdentity {
                name: "mcp_chrome_two".to_owned(),
                server_name: "chrome-devtools".to_owned(),
            },
        ],
    }
}

struct CountingResolver {
    resolutions: std::cell::Cell<usize>,
}

impl CapabilityResolver for CountingResolver {
    fn available(&self, model: &ModelId) -> Capabilities {
        Capabilities::for_model(model.as_str())
    }

    fn resolve(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        self.resolutions.set(self.resolutions.get() + 1);
        let metadata = trogonai_harness_gateway::GatewayMetadata {
            features: trogonai_harness_gateway::capabilities::ModelFeatures {
                vision: true,
                file_input: true,
                ..Default::default()
            },
            ..Default::default()
        };
        Ok(Capabilities::resolve(model.as_str(), Some(&metadata)))
    }

    fn catalog_unavailable(&self) -> bool {
        true
    }
}

#[test]
fn a_child_resolves_through_its_parent_until_it_is_cancelled() {
    let parent = CountingResolver {
        resolutions: std::cell::Cell::new(0),
    };
    let cancel = CancelToken::new();
    let child = ChildCapabilities::inherit(&parent, &cancel);
    let model = ModelId::new("child-model").expect("model");

    let resolved = child.resolve(&model).expect("a live child resolves");
    assert_eq!(
        resolved.image_input_support(),
        trogonai_harness_gateway::ImageInputSupport::Native
    );
    assert_eq!(child.available(&model), Capabilities::for_model("child-model"));
    assert!(child.catalog_unavailable());
    assert_eq!(parent.resolutions.get(), 1);

    cancel.cancel();
    assert_eq!(child.resolve(&model), Err(CancelledError));
    assert_eq!(parent.resolutions.get(), 1, "a cancelled child asks nothing");
}

#[test]
fn advertised_tools_drop_the_nested_subagent_entry() {
    assert_eq!(
        child_visible_tool_names(&["read".to_owned(), "subagent".to_owned()]),
        vec!["read".to_owned()]
    );
    let tools = vec![
        ToolSpec {
            name: ToolName::new("read").expect("name"),
            description: "read".to_owned(),
            input_schema: serde_json::json!({}),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::ToolName,
            permission_category: None,
        },
        ToolSpec {
            name: ToolName::new("subagent").expect("name"),
            description: "subagent".to_owned(),
            input_schema: serde_json::json!({}),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::ToolName,
            permission_category: None,
        },
    ];
    assert_eq!(without_subagent_tools(&tools).len(), 1);
}

#[test]
fn optional_credential_fields_match_only_when_both_absent_or_equal() {
    assert!(optional_credential_field_equal(None, None));
    assert!(!optional_credential_field_equal(Some("a"), None));
    assert!(optional_credential_field_equal(Some("team"), Some("team")));
}

#[test]
fn the_catalog_counts_only_tools_in_the_captured_view() {
    let view = view_of_one_server();
    let snapshot = model_catalog_for_view(Some(&view));

    assert_eq!(snapshot.servers.len(), 1);
    assert_eq!(snapshot.servers[0].name, "chrome-devtools");
    assert_eq!(snapshot.servers[0].availability, Availability::Ready);
    assert_eq!(snapshot.servers[0].tool_count, Some(2));
}

#[test]
fn a_tool_from_another_server_is_not_counted_against_this_one() {
    let mut view = view_of_one_server();
    view.tools.push(ToolIdentity {
        name: "mcp_other_one".to_owned(),
        server_name: "something-else".to_owned(),
    });

    let snapshot = model_catalog_for_view(Some(&view));

    assert_eq!(snapshot.servers[0].tool_count, Some(2));
}

#[test]
fn a_child_with_no_captured_view_is_told_about_no_servers() {
    assert_eq!(model_catalog_for_view(None), Snapshot::default());
}

#[test]
fn a_child_publishes_a_committed_change_nowhere_and_is_not_degraded() {
    assert!(!COMMITTED_FILE_HANDOFF_UNPUBLISHED.degraded());
}

fn admitted() -> AdmissionSnapshot {
    AdmissionSnapshot::captured(AdmissionInput::new("root", "child-1", "anthropic/claude-opus-5"))
        .expect("an admission this captured")
}

fn asked(text: &str) -> QueuedMessage {
    QueuedMessage::new(
        OperationId::new("op-1").expect("an operation id"),
        SessionId::new("01HZ").expect("a session name"),
        text,
        UnixMillis::new(1_700_000_000_000),
    )
}

fn routed() -> PromptRoute {
    PromptRoute {
        model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
        authorization: Credential::new("secret").expect("a non-empty credential").into(),
        credential_source: None,
    }
}

fn interrupted_checkpoint() -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(4).expect("a turn number"),
        user: UserTurn::new("keep going"),
        assistant_source: DurableBytes::new("as far as it got"),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::Uncertain,
        authority: TurnAuthority::new(
            ProviderId::Gateway,
            ModelId::new("anthropic/claude-sonnet-4").expect("a model name"),
        ),
        requested_fast_mode: true,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).expect("three"), 1, true)
            .expect("a budget that adds up"),
    }
}

#[test]
fn a_turn_that_paused_is_the_only_one_reported_as_paused() {
    assert_eq!(
        run_outcome(Some(TurnPresentationOutcome::Paused)),
        Ok(RunOutcome::Paused)
    );
    assert_eq!(
        run_outcome(Some(TurnPresentationOutcome::Completed)),
        Ok(RunOutcome::Completed)
    );
}

#[test]
fn a_turn_that_recorded_no_outcome_is_reported_as_failed() {
    assert_eq!(run_outcome(None), Err(ServiceError::ProviderFailed));
}

#[test]
fn a_child_whose_report_fell_due_says_so_rather_than_blaming_the_provider() {
    assert_eq!(
        child_run_outcome(
            Some(TurnPresentationOutcome::Failed),
            crate::finalization::FailedTurnCause::from_outcome(crate::finalization::PromptOutcome::ReportDue),
        ),
        Err(ServiceError::ReportDue)
    );
}

#[test]
fn the_admission_decides_effort_and_the_configuration_decides_the_rest() {
    let configured = AgentTurnSettings {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        result_limit: OutputLimit::default(),
        first_call_tool_choice: ToolChoice::Auto,
        fast_mode: true,
        effort: ReasoningEffort::Auto,
        routing: trogonai_harness_types::ProviderRouting::new(
            trogonai_harness_types::ProviderOrder::from_slugs(["bedrock"]).expect("a valid order"),
            false,
        ),
    };
    let mut admission = admitted();
    admission.effort = ReasoningEffort::Named(EffortName::new("high").expect("an effort name"));

    let settings = turn_settings(configured.clone(), &admission);

    assert_eq!(
        settings.effort,
        ReasoningEffort::Named(EffortName::new("high").expect("an effort name"))
    );
    assert!(settings.fast_mode);
    assert_eq!(settings.routing, configured.routing);
    assert_eq!(settings.first_call_tool_choice, configured.first_call_tool_choice);
}

fn starting(recovery_checkpoint: Option<RecoveryCheckpoint>) -> ChildTurnStart {
    ChildTurnStart {
        turn_id: TurnId::new(4),
        history: Vec::new(),
        recovery_checkpoint,
    }
}

#[test]
fn a_child_prompt_is_served_by_the_provider_its_parent_is_bound_to() {
    let prompt = queued_prompt(
        starting(None),
        &asked("go on"),
        &admitted(),
        routed(),
        trogonai_harness_types::ProviderId::Codex,
        AgentTurnSettings::default(),
    );

    assert_eq!(prompt.provider, trogonai_harness_types::ProviderId::Codex);
}

#[test]
fn a_prompt_with_no_checkpoint_resumes_nothing() {
    let prompt = queued_prompt(
        starting(None),
        &asked("go on"),
        &admitted(),
        routed(),
        trogonai_harness_types::ProviderId::Gateway,
        AgentTurnSettings::default(),
    );

    assert!(prompt.recovery.is_none());
}

#[test]
fn a_prompt_resuming_a_checkpoint_says_its_source_is_already_shown() {
    let prompt = queued_prompt(
        starting(Some(interrupted_checkpoint())),
        &asked("go on"),
        &admitted(),
        routed(),
        trogonai_harness_types::ProviderId::Gateway,
        AgentTurnSettings::default(),
    );

    let recovery = prompt.recovery.expect("a resumed turn");
    assert!(recovery.source_already_presented);
    assert_eq!(recovery.checkpoint, interrupted_checkpoint());
}

#[test]
fn a_prompt_carries_every_grant_the_admission_captured() {
    let mut admission = admitted();
    admission.grants = vec![
        SessionGrant::new("read_file", "src/**"),
        SessionGrant::new("run_command", "cargo test"),
    ];

    let prompt = queued_prompt(
        starting(None),
        &asked("go on"),
        &admission,
        routed(),
        trogonai_harness_types::ProviderId::Gateway,
        AgentTurnSettings::default(),
    );

    assert_eq!(prompt.grants.grants(), admission.grants.as_slice());
}

#[test]
fn a_child_prompt_runs_as_the_turn_it_was_queued_for() {
    let prompt = queued_prompt(
        starting(None),
        &asked("go on"),
        &admitted(),
        routed(),
        trogonai_harness_types::ProviderId::Gateway,
        AgentTurnSettings::default(),
    );

    assert_eq!(prompt.turn_id, TurnId::new(4));
    assert_eq!(prompt.prompt, "go on");
}

#[test]
fn a_child_shows_the_rendered_text_and_not_the_source_it_came_from() {
    assert_eq!(live_text(&TextEmission::AssistantSource("raw".to_owned())), None);
    assert_eq!(
        live_text(&TextEmission::AssistantRendered("shown".to_owned())),
        Some("shown")
    );
    assert_eq!(
        live_text(&TextEmission::Operational("trogonai-agent says".to_owned())),
        Some("trogonai-agent says")
    );
}

#[test]
fn every_gateway_refusal_is_filed_under_one_code() {
    let diagnostic = HttpFailureDiagnostic::of(
        HttpStatus::new(502),
        r#"{"error":{"code":"provider_error","message":"boom"}}"#,
    );

    assert_eq!(diagnostic.code(), "provider_http_error");
    assert!(diagnostic.detail().contains("API request failed"));
    assert!(diagnostic.detail().contains("502"));
}

#[test]
fn a_refusal_that_echoed_a_key_back_is_masked_before_it_is_recorded() {
    let secret = "abcdefghijklmnop";

    let diagnostic = HttpFailureDiagnostic::of(HttpStatus::new(503), &format!("API_KEY={secret}"));

    assert!(!diagnostic.detail().contains(secret));
    assert!(diagnostic.detail().contains("[redacted]"));
}

#[test]
fn a_child_admitted_to_no_servers_is_told_nothing_about_mcp() {
    let addition = catalog_addition(None);

    assert!(addition.message.is_none());
    assert_eq!(addition.notice, None);
}

#[test]
fn the_catalog_a_child_carries_names_the_servers_it_was_admitted_to() {
    let view = view_of_one_server();

    let addition = catalog_addition(Some(&view));

    let Some(Message::System { content, .. }) = addition.message else {
        panic!("the catalog belongs in a system message");
    };
    assert!(content.contains("chrome-devtools"));
}

#[test]
fn a_usage_report_that_names_neither_count_leaves_both_alone() {
    let tally = TurnTally::new();
    block_on(tally.report_usage(ReportedUsage {
        input: Some(11),
        output: Some(22),
    }));
    block_on(tally.report_usage(ReportedUsage {
        input: None,
        output: None,
    }));
    assert_eq!(tally.input_tokens(), 11);
    assert_eq!(tally.output_tokens(), 22);
}

#[test]
fn a_usage_report_naming_one_count_does_not_disturb_the_other() {
    let tally = TurnTally::new();
    block_on(tally.report_usage(ReportedUsage {
        input: Some(11),
        output: Some(22),
    }));
    block_on(tally.report_usage(ReportedUsage {
        input: Some(99),
        output: None,
    }));
    assert_eq!(tally.input_tokens(), 99);
    assert_eq!(tally.output_tokens(), 22);
}

#[test]
fn a_later_usage_report_overwrites_rather_than_accumulates() {
    let tally = TurnTally::new();
    block_on(tally.report_usage(ReportedUsage {
        input: Some(11),
        output: None,
    }));
    block_on(tally.report_usage(ReportedUsage {
        input: Some(4),
        output: None,
    }));
    assert_eq!(tally.input_tokens(), 4);
}

#[test]
fn a_turn_that_has_not_finished_has_recorded_no_outcome() {
    let tally = TurnTally::new();
    assert_eq!(tally.outcome(), None);
    assert_eq!(run_outcome(tally.outcome()), Err(ServiceError::ProviderFailed));
}

#[test]
fn the_last_outcome_recorded_is_the_one_that_stands() {
    let tally = TurnTally::new();
    block_on(tally.finalize_turn(TurnPresentationOutcome::Paused));
    block_on(tally.finalize_turn(TurnPresentationOutcome::Failed));
    assert_eq!(tally.outcome(), Some(TurnPresentationOutcome::Failed));
    assert_eq!(run_outcome(tally.outcome()), Err(ServiceError::ProviderFailed));
}

#[test]
fn a_paused_turn_is_the_one_outcome_the_caller_is_told_apart() {
    let tally = TurnTally::new();
    block_on(tally.finalize_turn(TurnPresentationOutcome::Paused));
    assert_eq!(run_outcome(tally.outcome()), Ok(RunOutcome::Paused));
}
