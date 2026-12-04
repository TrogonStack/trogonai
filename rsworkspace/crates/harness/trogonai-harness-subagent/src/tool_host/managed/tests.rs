use trogonai_harness_types::config::{ConversationLanguage, EffortName};
use trogonai_harness_types::history::{AssistantHistoryTurn, InterruptedHistoryTurn};
use trogonai_harness_types::{UserTurn, WorkId};

use super::*;
use crate::model_contract::ModelRequest;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_permissions::RootUserContext;
use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::service_tier::{ServiceTierPreference, ServiceTierSelection};

fn defaults() -> Defaults {
    Defaults {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        provider: trogonai_harness_types::ProviderId::Gateway,
        model: ModelId::new("rust-parent-model").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
        conversation_language: ConversationLanguage::default(),
    }
}

#[test]
fn creation_defaults_keep_parent_values_unless_the_request_overrides_them() {
    let parent = defaults();
    let inherited = effective_defaults(&parent, &DefaultsOverride::default(), None);
    assert_eq!(inherited.model.as_str(), "rust-parent-model");
    assert_eq!(inherited.effort, ReasoningEffort::Auto);

    let overridden = effective_defaults(
        &parent,
        &DefaultsOverride {
            model: Some(&ModelId::new("gpt-5.6-sol-fast").expect("a model name")),
            effort: Some(ReasoningEffort::Named(
                EffortName::new("medium").expect("an effort name"),
            )),
        },
        None,
    );
    assert_eq!(overridden.model.as_str(), "gpt-5.6-sol-fast");
    assert_eq!(overridden.effort.label(), "medium");
    assert_eq!(overridden.fast_mode, parent.fast_mode);

    let model_only = effective_defaults(
        &parent,
        &DefaultsOverride {
            model: Some(&ModelId::new("other-model").expect("a model name")),
            effort: None,
        },
        None,
    );
    assert_eq!(model_only.model.as_str(), "other-model");
    assert_eq!(model_only.effort, ReasoningEffort::Auto);
}

#[test]
fn creation_defaults_prefer_the_resolved_catalog_id_over_the_raw_override() {
    let parent = defaults();
    let resolved = effective_defaults(
        &parent,
        &DefaultsOverride {
            model: Some(&ModelId::new("terra-fast").expect("a model name")),
            effort: None,
        },
        Some(&ModelId::new("openai/gpt-5.6-terra-fast").expect("a model name")),
    );
    assert_eq!(resolved.model.as_str(), "openai/gpt-5.6-terra-fast");
}

#[test]
fn creation_defaults_ignore_a_resolved_model_when_there_was_no_override() {
    let parent = defaults();
    let no_override = effective_defaults(
        &parent,
        &DefaultsOverride::default(),
        Some(&ModelId::new("openai/gpt-5.6-terra-fast").expect("a model name")),
    );
    assert_eq!(no_override.model.as_str(), "rust-parent-model");
}

struct FixtureResolver(ModelCatalogMatch);

impl crate::tool_host::options::ModelOverrideResolver for FixtureResolver {
    fn resolve(&self, _raw_model: &str) -> ModelCatalogMatch {
        self.0.clone()
    }
}

#[test]
fn resolve_override_model_accepts_an_absent_override_without_consulting_the_resolver() {
    struct PanicsIfCalled;
    impl crate::tool_host::options::ModelOverrideResolver for PanicsIfCalled {
        fn resolve(&self, _raw_model: &str) -> ModelCatalogMatch {
            panic!("resolver must not be consulted when there is no override")
        }
    }
    let resolution = resolve_override_model(trogonai_harness_types::ProviderId::Gateway, None, Some(&PanicsIfCalled));
    assert_eq!(resolution, OverrideModelResolution::Accepted(None));
}

#[test]
fn resolve_override_model_passes_raw_ids_through_for_non_gateway_providers() {
    let resolver = FixtureResolver(ModelCatalogMatch::Unknown(Vec::new()));
    let resolution = resolve_override_model(
        trogonai_harness_types::ProviderId::Codex,
        Some("whatever-the-provider-accepts"),
        Some(&resolver),
    );
    assert_eq!(resolution, OverrideModelResolution::Accepted(None));
}

#[test]
fn resolve_override_model_accepts_the_canonical_id_on_a_unique_match() {
    let resolved_id = ModelId::new("openai/gpt-6-astra").expect("a model name");
    let resolver = FixtureResolver(ModelCatalogMatch::Matched(resolved_id.clone()));
    let resolution = resolve_override_model(
        trogonai_harness_types::ProviderId::Gateway,
        Some("astra"),
        Some(&resolver),
    );
    assert_eq!(resolution, OverrideModelResolution::Accepted(Some(resolved_id)));
}

#[test]
fn resolve_override_model_rejects_ambiguous_overrides_with_bounded_candidates() {
    let candidates = vec![
        ModelId::new("openai/gpt-5.6-terra").expect("a model name"),
        ModelId::new("openai/gpt-5.6-terra-fast").expect("a model name"),
    ];
    let resolver = FixtureResolver(ModelCatalogMatch::Ambiguous(candidates));
    let resolution = resolve_override_model(
        trogonai_harness_types::ProviderId::Gateway,
        Some("terra"),
        Some(&resolver),
    );
    match resolution {
        OverrideModelResolution::Rejected(result) => {
            assert_eq!(result.error_code, Some("ambiguous_model".to_owned()));
            let text = result.result.expect("failure guidance");
            assert!(text.contains("openai/gpt-5.6-terra"));
            assert!(text.contains("openai/gpt-5.6-terra-fast"));
        }
        OverrideModelResolution::Accepted(_) => panic!("ambiguous overrides must reject"),
    }
}

#[test]
fn resolve_override_model_rejects_unknown_overrides_with_bounded_suggestions() {
    let candidates = vec![ModelId::new("openai/gpt-6-astra").expect("a model name")];
    let resolver = FixtureResolver(ModelCatalogMatch::Unknown(candidates));
    let resolution = resolve_override_model(
        trogonai_harness_types::ProviderId::Gateway,
        Some("sdfkj"),
        Some(&resolver),
    );
    match resolution {
        OverrideModelResolution::Rejected(result) => {
            assert_eq!(result.error_code, Some("unknown_model".to_owned()));
            assert!(result.result.expect("failure guidance").contains("openai/gpt-6-astra"));
        }
        OverrideModelResolution::Accepted(_) => panic!("unknown overrides must reject"),
    }
}

#[test]
fn subagent_failure_result_distinguishes_runtime_cause_from_retained_partial_text() {
    let text = format_failed_result(
        Some("agent_turn_failed: SessionCommitFailed"),
        Some("one edit completed"),
    );
    assert!(text.contains("SessionCommitFailed"));
    assert!(text.ends_with("Partial result:\none edit completed"));

    let legacy = format_failed_result(None, Some(""));
    assert!(legacy.contains("failure reason unavailable"));
    assert!(!legacy.contains("Partial result:"));
}

#[test]
fn terminal_result_projects_every_managed_outcome_without_a_lifecycle_phase() {
    let completed = terminal_result(
        &ManagedObservation {
            phase: Phase::Finished,
            outcome: Some(WorkOutcome::Completed),
            failure: None,
            metrics: LiveMetricsSnapshot::default(),
        },
        Some("done"),
    );
    assert!(completed.ok);
    assert_eq!(completed.result.as_deref(), Some("done"));
    assert!(completed.error_code.is_none());

    for (outcome, error_code) in [
        (WorkOutcome::Failed, "child_failed"),
        (WorkOutcome::Cancelled, "child_cancelled"),
        (WorkOutcome::Interrupted, "child_interrupted"),
    ] {
        let projected = terminal_result(
            &ManagedObservation {
                phase: Phase::Interrupted,
                outcome: Some(outcome),
                failure: None,
                metrics: LiveMetricsSnapshot::default(),
            },
            Some("partial"),
        );
        assert!(!projected.ok);
        assert_eq!(projected.result.as_deref(), Some("partial"));
        assert_eq!(projected.error_code.as_deref(), Some(error_code));
    }

    let missing = terminal_result(
        &ManagedObservation {
            phase: Phase::Finished,
            outcome: Some(WorkOutcome::Completed),
            failure: None,
            metrics: LiveMetricsSnapshot::default(),
        },
        None,
    );
    assert!(!missing.ok);
    assert_eq!(missing.error_code.as_deref(), Some("child_result_unavailable"));
}

#[test]
fn assistant_text_for_work_reads_the_latest_matching_turn() {
    let history = vec![
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("first").for_work(WorkId::new("other-work").expect("a work id")),
            "wrong turn",
        ))),
        HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
            user: UserTurn::new("ask").for_work(WorkId::new("r-work").expect("a work id")),
            assistant: Some("partial answer".to_owned()),
            ..InterruptedHistoryTurn::cancelled(UserTurn::new("unused"))
        })),
    ];

    assert_eq!(assistant_text_for_work(&history, "r-work"), Some("partial answer"));
    assert_eq!(assistant_text_for_work(&history, "missing"), None);
}

#[test]
fn yielded_registry_tracks_one_continuation_per_work_id() {
    let child = SessionId::new("01J00000000000000000000001").expect("a session id");
    let work = WorkId::new("r-work").expect("a work id");
    let mut registry = YieldedWorkRegistry::default();
    registry
        .retain_yielded(child.clone(), work.clone(), 4096, MAX_YIELDED_CHILDREN)
        .expect("retain");
    assert!(registry.has_yielded_child(&child));
    assert!(registry.has_pending_yielded());
    registry
        .retain_yielded(child.clone(), work.clone(), 4096, MAX_YIELDED_CHILDREN)
        .expect("duplicate retain is idempotent");
    assert_eq!(registry.items().len(), 1);
    registry.acknowledge_yielded(&child, "r-work");
    assert!(!registry.has_pending_yielded());
    registry.remove_yielded(&child, "r-work");
    assert!(!registry.has_yielded_child(&child));
}

#[test]
fn yielded_registry_refuses_more_than_sixty_four_continuations() {
    let mut registry = YieldedWorkRegistry::default();
    for index in 0..MAX_YIELDED_CHILDREN {
        registry
            .retain_yielded(
                SessionId::new(format!("01J0000000000000000000{index:04}")).expect("a session id"),
                WorkId::new(format!("work-{index}")).expect("a work id"),
                1024,
                MAX_YIELDED_CHILDREN,
            )
            .expect("retain");
    }
    assert_eq!(
        registry.retain_yielded(
            SessionId::new("01J0000000000000000009999").expect("a session id"),
            WorkId::new("overflow").expect("a work id"),
            1024,
            MAX_YIELDED_CHILDREN,
        ),
        Err(RetainYieldedError::TooMany)
    );
}

#[test]
fn make_managed_work_carries_the_request_and_parent_context() {
    let request = ModelRequest::Run {
        task: "summarize the diff".to_owned(),
        model: None,
        effort: None,
        access: crate::configuration::ChildAccess::Full,
        isolation: crate::configuration::ChildIsolation::Shared,
    };
    let intent = RootUserContext::parse("current_request: review the PR\n").expect("intent");
    let evidence = RootUserEvidence::new(vec!["ship it".to_owned()]).expect("evidence");
    let options = ExecuteOptions {
        caller_id: SessionId::new("01J00000000000000000000001").expect("caller"),
        invocation_id: ToolCallId::new("q-call").expect("invocation"),
        parent_permission_mode: PermissionMode::Auto,
        root_user_intent_context: Some(intent),
        root_user_evidence: Some(evidence),
        defaults: Defaults {
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            provider: trogonai_harness_types::ProviderId::Gateway,
            model: ModelId::new("rust-parent-model").expect("model"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("effort")),
            fast_mode: false,
            conversation_language: ConversationLanguage::default(),
        },
        max_result_bytes: 4096,
        timestamp_ms: UnixMillis::new(9_000),
        relationship_approval_id: None,
        identity_epoch: None,
        progress: None,
        model_override_resolver: Box::new(crate::tool_host::options::CatalogSnapshotResolver::none()),
    };

    let work = make_managed_work("op-1", &request, &options);
    assert_eq!(work.id, "op-1");
    assert_eq!(work.message, "summarize the diff");
    assert_eq!(work.request_fingerprint, request_fingerprint(&request));
    assert!(work.root_user_intent_context.contains("review the PR"));
    assert_eq!(work.root_user_messages, vec!["ship it".to_owned()]);
    assert!(work.root_user_evidence_complete);
    assert_eq!(work.permission_mode, PermissionMode::Auto);
    assert_eq!(work.created_at_ms, 9_000);
}

#[test]
fn managed_admission_helpers_build_the_three_outcomes() {
    let child = SessionId::new("01J00000000000000000000002").expect("child");
    assert_eq!(
        managed_admission_ready(child.clone()),
        ManagedAdmission::Ready {
            child_id: child.clone()
        }
    );
    assert_eq!(
        managed_admission_rejected(Some(child.clone()), "child_busy"),
        ManagedAdmission::Rejected {
            child_id: Some(child),
            code: "child_busy"
        }
    );
}

#[test]
fn complete_managed_result_prefers_failure_text_over_assistant_text() {
    let encoded = complete_managed_result(
        &ManagedObservation {
            phase: Phase::Finished,
            outcome: Some(WorkOutcome::Failed),
            failure: Some(ModelFailureDiagnostic::new("agent_turn_failed")),
            metrics: LiveMetricsSnapshot::default(),
        },
        Some("partial answer"),
    );
    assert!(!encoded.success);
    assert!(encoded.body.contains("agent_turn_failed"));
    assert!(encoded.body.contains("partial answer"));
}

#[test]
fn encode_model_answer_matches_the_contract_envelope() {
    let encoded = encode_model_answer(&ModelAnswer {
        ok: true,
        result: Some("done".to_owned()),
        ..ModelAnswer::default()
    });
    assert_eq!(encoded, r#"{"ok":true,"result":"done","error_code":null}"#);

    let pending = encode_model_answer(&ModelAnswer {
        ok: false,
        pending: true,
        error_code: Some("child_busy".to_owned()),
        ..ModelAnswer::default()
    });
    assert!(pending.contains(r#""pending":true"#));
    assert!(pending.contains(r#""error_code":"child_busy""#));
}

#[test]
fn managed_caller_is_root_matches_the_execute_managed_guard() {
    let root = SessionId::new("01J00000000000000000000001").expect("root");
    let other = SessionId::new("01J00000000000000000000002").expect("other");
    assert!(managed_caller_is_root(&root, &root));
    assert!(!managed_caller_is_root(&other, &root));
}

#[test]
fn managed_error_results_encode_the_contract_envelope() {
    let refusal = managed_caller_unavailable_result();
    assert!(!refusal.success);
    assert!(refusal.body.contains(r#""error_code":"caller_unavailable""#));

    let observation = managed_observation_failure(ManagedObservationError::StateUnavailable);
    assert!(!observation.success);
    assert!(observation.body.contains(r#""error_code":"state_unavailable""#));
}

#[test]
fn encode_steering_pending_wraps_the_pending_answer() {
    let child = SessionId::new("01J00000000000000000000003").expect("child");
    let encoded = encode_steering_pending(&child, "work-9");
    assert!(encoded.success);
    assert!(encoded.body.contains(r#""pending":true"#));
    assert!(encoded.body.contains("work_id=work-9"));
}

#[test]
fn fresh_managed_child_state_marks_a_subagent_child_and_work_id() {
    let child = SessionId::new("01J00000000000000000000004").expect("child");
    let work = WorkId::new("op-1").expect("work");
    let defaults = Defaults {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        provider: trogonai_harness_types::ProviderId::Gateway,
        model: ModelId::new("rust-parent-model").expect("model"),
        effort: ReasoningEffort::Auto,
        fast_mode: true,
        conversation_language: ConversationLanguage::new("pt-BR").expect("language"),
    };
    let state = fresh_managed_child_state(
        child.clone(),
        WorkspaceRoot::new("/work").expect("root"),
        work.clone(),
        &defaults,
        UnixMillis::new(42),
    );
    assert_eq!(state.id, child);
    assert_eq!(state.last_subagent_work_id, Some(work));
    assert!(state.subagent_child);
    assert_eq!(state.created_at.as_millis(), 42);
    assert_eq!(state.preferences.model.as_str(), "rust-parent-model");
    assert!(state.preferences.fast_mode);
    assert_eq!(state.conversation_language.as_str(), "pt-BR");
}

#[test]
fn managed_work_still_running_matches_the_observation_loop() {
    assert!(managed_work_still_running(Phase::Running));
    assert!(managed_work_still_running(Phase::AwaitingApproval));
    assert!(!managed_work_still_running(Phase::Idle));
    assert!(!managed_work_still_running(Phase::Finished));
}

#[test]
fn steering_pending_answer_carries_the_child_and_work_ids() {
    let child = SessionId::new("01J00000000000000000000003").expect("child");
    let answer = steering_pending_answer(&child, "work-9");
    assert!(answer.ok);
    assert!(answer.pending);
    assert!(
        answer
            .result
            .as_deref()
            .is_some_and(|text| text.contains("child_id=01J00000000000000000000003"))
    );
    assert!(
        answer
            .result
            .as_deref()
            .is_some_and(|text| text.contains("work_id=work-9"))
    );
}

#[test]
fn collect_yielded_results_skips_items_without_a_captured_body() {
    let child = SessionId::new("01J00000000000000000000004").expect("child");
    let work = WorkId::new("r-work").expect("work");
    let items = vec![
        YieldedWork {
            child_id: child.clone(),
            work_id: work.clone(),
            max_result_bytes: 1024,
            result: Some(ManagedExecutionResult {
                success: true,
                body: "done".to_owned(),
                final_status: None,
            }),
            delivered: false,
        },
        YieldedWork {
            child_id: child.clone(),
            work_id: WorkId::new("s-work").expect("work"),
            max_result_bytes: 1024,
            result: None,
            delivered: false,
        },
    ];
    let collected = collect_yielded_results(&items);
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].body, "done");
}

#[test]
fn feedback_updates_follow_continuations_with_acknowledgement_sequences() {
    let child = SessionId::new("01J00000000000000000000004").expect("child");
    let continuation = YieldedResult {
        child_id: child.clone(),
        work_id: WorkId::new("r-work").expect("work"),
        body: "done".to_owned(),
        max_result_bytes: 1024,
        delivered: false,
        receipt_sequence: 0,
    };
    let results = append_feedback_yielded_results(
        vec![continuation],
        &[
            crate::managed_owner::FeedbackUpdate {
                child_id: child.clone(),
                operation_id: "feedback-1".to_owned(),
                delivery: SteeringDelivery::Applied,
            },
            crate::managed_owner::FeedbackUpdate {
                child_id: child,
                operation_id: "feedback-2".to_owned(),
                delivery: SteeringDelivery::NotApplied,
            },
        ],
        4096,
    );

    assert_eq!(results.len(), 3);
    assert_eq!(results[0].receipt_sequence, 0);
    assert_eq!(results[1].receipt_sequence, 2);
    assert!(results[1].body.contains(r#""delivery":"applied""#));
    assert_eq!(results[2].receipt_sequence, 3);
    assert!(results[2].body.contains(r#""error_code":"feedback_not_applied""#));
    assert_eq!(steering_delivery_from_sequence(1), Some(SteeringDelivery::Queued));
    assert_eq!(steering_delivery_from_sequence(2), Some(SteeringDelivery::Applied));
    assert_eq!(steering_delivery_from_sequence(3), Some(SteeringDelivery::NotApplied));
    assert_eq!(steering_delivery_from_sequence(0), None);
    assert_eq!(steering_delivery_from_sequence(4), None);
}

fn parent_registry() -> Registry {
    Registry::new("01J00000000000000000000001").expect("parent")
}

fn sample_run_request() -> ModelRequest {
    ModelRequest::Run {
        task: "summarize".to_owned(),
        model: None,
        effort: None,
        access: crate::configuration::ChildAccess::Full,
        isolation: crate::configuration::ChildIsolation::Shared,
    }
}

fn sample_options() -> ExecuteOptions<'static> {
    ExecuteOptions {
        caller_id: SessionId::new("01J00000000000000000000001").expect("caller"),
        invocation_id: trogonai_harness_types::ToolCallId::new("q-call").expect("invocation"),
        parent_permission_mode: trogonai_harness_contracts::permission::PermissionMode::Auto,
        root_user_intent_context: None,
        root_user_evidence: None,
        defaults: defaults(),
        max_result_bytes: 4096,
        timestamp_ms: UnixMillis::new(1),
        relationship_approval_id: None,
        identity_epoch: None,
        progress: None,
        model_override_resolver: Box::new(crate::tool_host::options::CatalogSnapshotResolver::none()),
    }
}

#[test]
fn admit_managed_work_appends_a_one_off_child_for_run() {
    let mut registry = parent_registry();
    let request = sample_run_request();
    let active = make_managed_work("op-1", &request, &sample_options());
    let new_child = SessionId::new("01J00000000000000000000005").expect("child");
    let admission = admit_managed_work(
        &mut registry,
        &request,
        "op-1",
        active,
        new_child,
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("admit");
    assert_eq!(
        admission,
        ManagedAdmission::Ready {
            child_id: SessionId::new("01J00000000000000000000005").expect("child")
        }
    );
    assert_eq!(registry.children.len(), 1);
    assert_eq!(registry.children[0].phase, Phase::Running);
}

#[test]
fn admit_managed_work_rejects_a_conflicting_operation_replay() {
    let mut registry = parent_registry();
    let request = sample_run_request();
    let active = make_managed_work("op-1", &request, &sample_options());
    let child = SessionId::new("01J00000000000000000000006").expect("child");
    admit_managed_work(
        &mut registry,
        &request,
        "op-1",
        active.clone(),
        child.clone(),
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("first admit");
    registry.children[0].last_work_id = Some("op-1".to_owned());
    registry.children[0].active = None;
    registry.children[0].last_request_fingerprint = Some(active.request_fingerprint);

    let changed = ModelRequest::Run {
        task: "different task".to_owned(),
        model: None,
        effort: None,
        access: crate::configuration::ChildAccess::Full,
        isolation: crate::configuration::ChildIsolation::Shared,
    };
    let replay = admit_managed_work(
        &mut registry,
        &changed,
        "op-1",
        make_managed_work("op-1", &changed, &sample_options()),
        SessionId::new("01J00000000000000000000007").expect("unused"),
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("replay");
    assert_eq!(
        replay,
        ManagedAdmission::Rejected {
            child_id: Some(child),
            code: "operation_conflict"
        }
    );
}

#[test]
fn admit_managed_work_completes_when_the_operation_already_finished() {
    let mut registry = parent_registry();
    let request = sample_run_request();
    let active = make_managed_work("op-1", &request, &sample_options());
    let child = SessionId::new("01J00000000000000000000008").expect("child");
    admit_managed_work(
        &mut registry,
        &request,
        "op-1",
        active.clone(),
        child.clone(),
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("admit");
    registry.children[0].phase = Phase::Finished;
    registry.children[0].active = None;
    registry.children[0].last_work_id = Some("op-1".to_owned());
    registry.children[0].last_outcome = Some(WorkOutcome::Completed);
    registry.children[0].last_request_fingerprint = Some(active.request_fingerprint);

    let replay = admit_managed_work(
        &mut registry,
        &request,
        "op-1",
        active,
        SessionId::new("01J00000000000000000000009").expect("unused"),
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("replay");
    assert!(matches!(replay, ManagedAdmission::Completed { .. }));
}

#[test]
fn admit_managed_work_refuses_message_overrides_after_create() {
    let mut registry = parent_registry();
    let request = ModelRequest::Message {
        agent: "reviewer".to_owned(),
        instructions: Some("check style".to_owned()),
        message: "ship it".to_owned(),
        model: Some(ModelId::new("other-model").expect("model")),
        effort: None,
    };
    let child = SessionId::new("01J00000000000000000000010").expect("child");
    registry
        .append_persistent(child.as_str(), "reviewer", "check style", {
            let base = sample_run_request();
            make_managed_work("seed", &base, &sample_options())
        })
        .expect("seed");
    registry.children[0].phase = Phase::Idle;
    registry.children[0].active = None;

    let admission = admit_managed_work(
        &mut registry,
        &request,
        "op-2",
        make_managed_work("op-2", &request, &sample_options()),
        SessionId::new("01J00000000000000000000011").expect("unused"),
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("admit");
    assert_eq!(
        admission,
        ManagedAdmission::Rejected {
            child_id: Some(child),
            code: "override_after_create"
        }
    );
}

#[test]
fn admit_managed_work_steers_a_running_persistent_child_without_overlay_changes() {
    let mut registry = parent_registry();
    let request = ModelRequest::Message {
        agent: "reviewer".to_owned(),
        instructions: None,
        message: "parent feedback".to_owned(),
        model: None,
        effort: None,
    };
    let child = SessionId::new("01J00000000000000000000012").expect("child");
    registry
        .append_persistent(child.as_str(), "reviewer", "check style", {
            make_managed_work("seed", &sample_run_request(), &sample_options())
        })
        .expect("seed");
    registry.children[0].active = Some(ActiveWork {
        id: "active-work".to_owned(),
        request_fingerprint: request_fingerprint(&request),
        message: "seed".to_owned(),
        root_user_intent_context: String::new(),
        root_user_messages: Vec::new(),
        root_user_evidence_complete: false,
        permission_mode: trogonai_harness_contracts::permission::PermissionMode::Auto,
        created_at_ms: 1,
    });

    let admission = admit_managed_work(
        &mut registry,
        &request,
        "op-3",
        make_managed_work("op-3", &request, &sample_options()),
        SessionId::new("01J00000000000000000000013").expect("unused"),
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("admit");
    assert_eq!(
        admission,
        ManagedAdmission::Feedback {
            child_id: child.clone(),
            work_id: WorkId::new("active-work").expect("work"),
        }
    );
}

#[test]
fn admit_managed_work_refuses_instruction_overlay_while_a_child_is_running() {
    let mut registry = parent_registry();
    let request = ModelRequest::Message {
        agent: "reviewer".to_owned(),
        instructions: Some("new overlay".to_owned()),
        message: "another pass".to_owned(),
        model: None,
        effort: None,
    };
    let child = SessionId::new("01J00000000000000000000014").expect("child");
    registry
        .append_persistent(child.as_str(), "reviewer", "check style", {
            make_managed_work("seed", &sample_run_request(), &sample_options())
        })
        .expect("seed");

    let admission = admit_managed_work(
        &mut registry,
        &request,
        "op-4",
        make_managed_work("op-4", &request, &sample_options()),
        SessionId::new("01J00000000000000000000015").expect("unused"),
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("admit");
    assert_eq!(
        admission,
        ManagedAdmission::Rejected {
            child_id: Some(child),
            code: "child_busy"
        }
    );
}
#[test]
fn a_full_continuation_registry_has_room_only_for_work_it_already_holds() {
    let mut yielded = YieldedWorkRegistry::default();
    let child = SessionId::new("01J00000000000000000000093").expect("child");
    yielded
        .retain_yielded(child, WorkId::new("held").expect("work"), 4096, 1)
        .expect("room for one");
    assert!(yielded.has_room_for("held", 1));
    assert!(!yielded.has_room_for("another", 1));
    assert!(yielded.has_room_for("another", 2));
}

#[test]
fn a_full_registry_refuses_a_run_as_child_limit_reached_not_as_an_error() {
    let mut registry = parent_registry();
    let request = sample_run_request();
    for index in 0..MAX_CHILDREN {
        registry
            .append_one_off(
                &format!("01J0000000000000000{index:07}"),
                make_managed_work(&format!("seed-{index}"), &request, &sample_options()),
            )
            .expect("room for the seed");
    }
    let admission = admit_managed_work(
        &mut registry,
        &request,
        "op-full",
        make_managed_work("op-full", &request, &sample_options()),
        SessionId::new("01J00000000000000000000099").expect("child"),
        RunningCapacity::Available,
        |_| false,
        |_| Ok(()),
    )
    .expect("a full registry is a refusal, not an error");
    assert_eq!(
        admission,
        ManagedAdmission::Rejected {
            child_id: None,
            code: "child_limit_reached"
        }
    );
    assert_eq!(registry.children.len(), MAX_CHILDREN);
}

#[test]
fn child_limit_reached_is_answered_without_retry_and_with_what_to_do_instead() {
    let result = managed_error_result(ChildLimit::ChildCount.code());
    let body: serde_json::Value = serde_json::from_str(&result.body).expect("json");
    assert!(!result.success);
    assert_eq!(body["error_code"], "child_limit_reached");
    assert_ne!(body["retryable"], serde_json::Value::Bool(true));
    assert_eq!(body["result"], ChildLimit::ChildCount.guidance());
}

#[test]
fn an_exhausted_running_cap_refuses_a_new_run_without_adding_a_child() {
    let mut registry = parent_registry();
    let request = sample_run_request();
    let admission = admit_managed_work(
        &mut registry,
        &request,
        "op-busy",
        make_managed_work("op-busy", &request, &sample_options()),
        SessionId::new("01J00000000000000000000098").expect("child"),
        RunningCapacity::Exhausted,
        |_| false,
        |_| Ok(()),
    )
    .expect("admit");
    assert_eq!(
        admission,
        ManagedAdmission::Rejected {
            child_id: None,
            code: "too_many_running_children"
        }
    );
    assert!(registry.children.is_empty());
}

#[test]
fn an_exhausted_running_cap_still_lets_feedback_reach_a_running_child() {
    let mut registry = parent_registry();
    let request = ModelRequest::Message {
        agent: "reviewer".to_owned(),
        instructions: None,
        message: "parent feedback".to_owned(),
        model: None,
        effort: None,
    };
    let child = SessionId::new("01J00000000000000000000097").expect("child");
    registry
        .append_persistent(
            child.as_str(),
            "reviewer",
            "check style",
            make_managed_work("seed", &sample_run_request(), &sample_options()),
        )
        .expect("seed");
    let admission = admit_managed_work(
        &mut registry,
        &request,
        "op-steer",
        make_managed_work("op-steer", &request, &sample_options()),
        SessionId::new("01J00000000000000000000096").expect("unused"),
        RunningCapacity::Exhausted,
        |_| false,
        |_| Ok(()),
    )
    .expect("admit");
    assert!(matches!(admission, ManagedAdmission::Feedback { .. }));
}

#[test]
fn an_exhausted_running_cap_refuses_to_wake_an_idle_persistent_child() {
    let mut registry = parent_registry();
    let request = ModelRequest::Message {
        agent: "reviewer".to_owned(),
        instructions: None,
        message: "another pass".to_owned(),
        model: None,
        effort: None,
    };
    let child = SessionId::new("01J00000000000000000000095").expect("child");
    registry
        .append_persistent(
            child.as_str(),
            "reviewer",
            "check style",
            make_managed_work("seed", &sample_run_request(), &sample_options()),
        )
        .expect("seed");
    registry.children[0].phase = Phase::Idle;
    registry.children[0].active = None;
    let admission = admit_managed_work(
        &mut registry,
        &request,
        "op-wake",
        make_managed_work("op-wake", &request, &sample_options()),
        SessionId::new("01J00000000000000000000094").expect("unused"),
        RunningCapacity::Exhausted,
        |_| false,
        |_| Ok(()),
    )
    .expect("admit");
    assert_eq!(
        admission,
        ManagedAdmission::Rejected {
            child_id: Some(child),
            code: "too_many_running_children"
        }
    );
    assert_eq!(registry.children[0].phase, Phase::Idle);
}

#[test]
fn an_explicit_process_off_is_inherited_by_managed_children() {
    for baseline in [ServiceTierPreference::Off, ServiceTierPreference::Ultrafast] {
        let selection = ServiceTierSelection {
            persisted: baseline,
            process_override: Some(ServiceTierPreference::Off),
        };
        let mut defaults = defaults();
        defaults.service_tier = selection.effective();
        let child = fresh_managed_child_state(
            SessionId::new("child-tier").unwrap(),
            WorkspaceRoot::new("/work").unwrap(),
            WorkId::new("tier-work").unwrap(),
            &defaults,
            UnixMillis::new(42),
        );
        assert_eq!(child.preferences.service_tier, ServiceTierPreference::Off);
        let configuration = crate::configuration::Configuration::new(crate::name::SubagentName::new("child").unwrap());
        assert_eq!(
            crate::execution::preferences::resolve_turn_preferences(&configuration, &child.preferences).service_tier,
            ServiceTierPreference::Off
        );
    }
}
