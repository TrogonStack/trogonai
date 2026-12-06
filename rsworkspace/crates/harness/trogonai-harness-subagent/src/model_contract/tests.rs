use trogonai_harness_types::config::EffortName;

use super::*;
use crate::command::{Command, CreateCommand, CreateInput};

#[test]
fn minimal_request_validation_owns_one_off_and_persistent_intent() {
    let run = validate_request(RequestInput::Run(RunInput {
        task: "review this".to_owned(),
        ..RunInput::default()
    }))
    .expect("a run request");
    assert_eq!(run.action(), Action::Run);
    assert_eq!(plan(run, None), Plan::CreateOneOff);

    let message = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: Some("Review strictly.".to_owned()),
        message: "review this".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("a message request");
    assert_eq!(message.action(), Action::Message);
    assert_eq!(
        match &message {
            ModelRequest::Message { instructions, .. } => instructions.clone(),
            _ => None,
        },
        Some("Review strictly.".to_owned())
    );
    assert_eq!(plan(message, None), Plan::CreatePersistent);
    assert_eq!(
        validate_request(RequestInput::Message(MessageInput {
            agent: "reviewer".to_owned(),
            instructions: Some(String::new()),
            message: "review this".to_owned(),
            model: None,
            effort: None,
        })),
        Err(ModelValidationError::InvalidInstructions)
    );
}

#[test]
fn persistent_instruction_updates_participate_in_operation_identity() {
    let inherited = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: None,
        message: "review this".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("inherited");
    let strict = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: Some("Review strictly.".to_owned()),
        message: "review this".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("strict");
    let security = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: Some("Review security.".to_owned()),
        message: "review this".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("security");
    assert_ne!(request_fingerprint(&inherited), request_fingerprint(&strict));
    assert_ne!(request_fingerprint(&strict), request_fingerprint(&security));
}

#[test]
fn creation_overrides_validate_and_participate_in_operation_identity() {
    let plain = validate_request(RequestInput::Run(RunInput {
        task: "review this".to_owned(),
        ..RunInput::default()
    }))
    .expect("plain");
    let routed = validate_request(RequestInput::Run(RunInput {
        task: "review this".to_owned(),
        model: Some("gpt-5.6-sol-fast".to_owned()),
        effort: Some("medium".to_owned()),
        access: None,
        isolation: None,
    }))
    .expect("routed");
    assert_eq!(
        match &routed {
            ModelRequest::Run { model, .. } => model.as_ref().map(ModelId::as_str),
            _ => None,
        },
        Some("gpt-5.6-sol-fast")
    );
    assert_eq!(
        match &routed {
            ModelRequest::Run { effort, .. } => effort.as_ref().map(ReasoningEffort::label),
            _ => None,
        },
        Some("medium")
    );
    assert!(!plain.override_().present());
    assert!(routed.override_().present());
    let plain_digest = request_fingerprint(&plain);
    let mut hasher = ContentHasher::new();
    hasher.update(REQUEST_DOMAIN);
    hasher.update(b"run");
    hasher.update(b"\x00");
    hasher.update(b"review this");
    assert_eq!(plain_digest, hasher.finish());
    assert_ne!(plain_digest, request_fingerprint(&routed));

    let rerouted = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: None,
        message: "review this".to_owned(),
        model: None,
        effort: Some("high".to_owned()),
    }))
    .expect("rerouted");
    assert!(match &rerouted {
        ModelRequest::Message { model, effort, .. } => {
            model.is_none() && effort.as_ref().is_some_and(|value| value.label() == "high")
        }
        _ => false,
    });

    assert_eq!(
        validate_request(RequestInput::Run(RunInput {
            task: "t".to_owned(),
            model: Some(String::new()),
            effort: None,
            access: None,
            isolation: None,
        })),
        Err(ModelValidationError::InvalidModel)
    );
    assert_eq!(
        validate_request(RequestInput::Run(RunInput {
            task: "t".to_owned(),
            model: None,
            effort: Some("not an effort!".to_owned()),
            access: None,
            isolation: None,
        })),
        Err(ModelValidationError::InvalidEffort)
    );
}

#[test]
fn persistent_planning_derives_continuation_steering_and_busy_overlay_changes() {
    let message = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: None,
        message: "continue".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("message");
    assert_eq!(
        plan(
            message.clone(),
            Some(ManagedSnapshot {
                kind: ManagedChildKind::Persistent,
                phase: ManagedChildPhase::Idle,
            })
        ),
        Plan::ContinuePersistent
    );
    assert_eq!(
        plan(
            message.clone(),
            Some(ManagedSnapshot {
                kind: ManagedChildKind::Persistent,
                phase: ManagedChildPhase::Running,
            })
        ),
        Plan::SteerPersistent
    );
    let overlay = validate_request(RequestInput::Message(MessageInput {
        agent: "reviewer".to_owned(),
        instructions: Some("new overlay".to_owned()),
        message: "continue".to_owned(),
        model: None,
        effort: None,
    }))
    .expect("overlay");
    assert_eq!(
        plan(
            overlay,
            Some(ManagedSnapshot {
                kind: ManagedChildKind::Persistent,
                phase: ManagedChildPhase::Running,
            })
        ),
        Plan::Reject(RejectCode::ChildBusy)
    );
}

#[test]
fn feedback_result_encodes_delivery_and_not_applied_failure() {
    let queued = feedback_result(SteeringDelivery::Queued);
    assert!(queued.ok);
    assert_eq!(queued.delivery, Some(SteeringDelivery::Queued));
    assert_eq!(
        encode_result_alloc(&queued),
        concat!(
            r#"{"ok":true,"result":"Feedback queued for the running child. "#,
            r#"Its result will arrive automatically.","error_code":null,"delivery":"queued"}"#
        )
    );

    let not_applied = feedback_result(SteeringDelivery::NotApplied);
    assert!(!not_applied.ok);
    assert_eq!(not_applied.error_code.as_deref(), Some("feedback_not_applied"));
    assert_eq!(
        encode_result_alloc(&ModelContractResult {
            ok: true,
            pending: true,
            delivery: Some(SteeringDelivery::Applied),
            ..ModelContractResult::default()
        }),
        r#"{"ok":true,"result":null,"error_code":null,"pending":true,"delivery":"applied"}"#
    );
}

#[test]
fn terminal_result_omits_scheduler_identities_and_phases() {
    let encoded = encode_result_alloc(&ModelContractResult {
        ok: true,
        result: Some("review complete".to_owned()),
        ..ModelContractResult::default()
    });
    assert!(encoded.contains(r#""result":"review complete""#));
    assert!(!encoded.contains("retryable"));
    assert!(!encoded.contains("requested"));
    assert!(!encoded.contains("cursor"));
    assert!(!encoded.contains("operation_id"));
    assert!(!encoded.contains("child_id"));
    assert!(!encoded.contains("status"));
}

#[test]
fn a_run_that_names_no_access_fingerprints_as_it_always_did() {
    let omitted = validate_request(RequestInput::Run(RunInput {
        task: "review this".to_owned(),
        ..RunInput::default()
    }))
    .expect("omitted");
    let full = validate_request(RequestInput::Run(RunInput {
        task: "review this".to_owned(),
        access: Some(ChildAccess::Full),
        ..RunInput::default()
    }))
    .expect("full");
    let read_only = validate_request(RequestInput::Run(RunInput {
        task: "review this".to_owned(),
        access: Some(ChildAccess::ReadOnly),
        ..RunInput::default()
    }))
    .expect("read only");

    let mut hasher = ContentHasher::new();
    hasher.update(REQUEST_DOMAIN);
    hasher.update(b"run");
    hasher.update(b"\x00");
    hasher.update(b"review this");
    let before_access_existed = hasher.finish();
    assert_eq!(request_fingerprint(&omitted), before_access_existed);
    assert_eq!(request_fingerprint(&full), before_access_existed);
    assert_ne!(
        request_fingerprint(&read_only),
        before_access_existed,
        "a read-only run must not replay as the full one it narrows"
    );
    assert_eq!(read_only.access(), ChildAccess::ReadOnly);
}

#[test]
fn a_full_run_is_written_down_without_an_access_and_read_back_as_full() {
    let full = ModelRequest::Run {
        task: "review this".to_owned(),
        model: None,
        effort: None,
        access: ChildAccess::Full,
        isolation: ChildIsolation::Shared,
    };
    let written = serde_json::to_value(&full).expect("a request serializes");
    assert!(written["Run"].get("access").is_none());
    let earlier: ModelRequest =
        serde_json::from_value(serde_json::json!({"Run": {"task": "review this", "model": null, "effort": null}}))
            .expect("a request written before access existed");
    assert_eq!(earlier, full);

    let read_only = ModelRequest::Run {
        task: "review this".to_owned(),
        model: None,
        effort: None,
        access: ChildAccess::ReadOnly,
        isolation: ChildIsolation::Shared,
    };
    let written = serde_json::to_value(&read_only).expect("a request serializes");
    assert_eq!(written["Run"]["access"], "read_only");
    let reread: ModelRequest = serde_json::from_value(written).expect("reads back");
    assert_eq!(reread, read_only);
}

#[test]
fn a_one_off_create_keeps_its_access_when_it_becomes_a_run() {
    let command = Command::Create(
        CreateCommand::validated(CreateInput {
            name: Some("reviewer".to_owned()),
            mode: Some(Mode::OneOff),
            prompt: Some("review the diff".to_owned()),
            access: Some(ChildAccess::ReadOnly),
            ..CreateInput::default()
        })
        .expect("valid create"),
    );
    let request = managed_request_from_command(&command).expect("one-off create maps");
    assert_eq!(request.access(), ChildAccess::ReadOnly);
}

#[test]
fn effort_named_medium_parses_for_override() {
    let effort = ReasoningEffort::Named(EffortName::new("medium").expect("an effort"));
    assert_eq!(effort.label(), "medium");
}

#[test]
fn managed_request_from_command_maps_one_off_create_to_run() {
    let command = Command::Create(
        CreateCommand::validated(CreateInput {
            name: Some("reviewer".to_owned()),
            mode: Some(Mode::OneOff),
            prompt: Some("review the diff".to_owned()),
            ..CreateInput::default()
        })
        .expect("valid create"),
    );
    let request = managed_request_from_command(&command).expect("one-off create maps");
    assert_eq!(request.run_task(), Some("review the diff"));

    let persistent = Command::Create(
        CreateCommand::validated(CreateInput {
            name: Some("reviewer".to_owned()),
            mode: Some(Mode::Persistent),
            prompt: Some("stay available".to_owned()),
            ..CreateInput::default()
        })
        .expect("valid persistent create"),
    );
    assert!(managed_request_from_command(&persistent).is_none());
}

fn model_id(raw: &str) -> ModelId {
    ModelId::new(raw).expect("a model name")
}

#[test]
fn model_override_catalog_matching_resolves_rejects_and_suggests() {
    let ids = [
        model_id("anthropic/claude-fable-5.1"),
        model_id("openai/gpt-5.6-terra"),
        model_id("openai/gpt-5.6-terra-fast"),
        model_id("openai/gpt-6-astra"),
    ];

    assert_eq!(match_catalog_model(&[], "terra"), ModelCatalogMatch::NoCatalog);

    assert_eq!(
        match_catalog_model(&ids, "OpenAI/GPT-6-ASTRA"),
        ModelCatalogMatch::Matched(model_id("openai/gpt-6-astra"))
    );

    assert_eq!(
        match_catalog_model(&ids, "gpt-5.6-terra-fast"),
        ModelCatalogMatch::Matched(model_id("openai/gpt-5.6-terra-fast"))
    );

    assert_eq!(
        match_catalog_model(&ids, "terra"),
        ModelCatalogMatch::Ambiguous(vec![
            model_id("openai/gpt-5.6-terra"),
            model_id("openai/gpt-5.6-terra-fast"),
        ])
    );

    assert_eq!(
        match_catalog_model(&ids, "skldjf"),
        ModelCatalogMatch::Unknown(Vec::new())
    );
}

#[test]
fn model_override_catalog_matching_never_resolves_token_only_paraphrases() {
    let ids = [
        model_id("openai/gpt-5.6-terra-fast"),
        model_id("anthropic/claude-fable-5.1"),
    ];
    // Every query token appears in the target ID, but the query is not a
    // substring of it: token-band scores must not resolve silently.
    assert_eq!(
        match_catalog_model(&ids, "gpt 5.6 terra fast"),
        ModelCatalogMatch::Unknown(vec![model_id("openai/gpt-5.6-terra-fast")])
    );
}

#[test]
fn model_override_catalog_matching_keeps_weak_matches_as_suggestions() {
    let ids = [model_id("openai/gpt-6-astra"), model_id("openai/gpt-5.6-terra")];
    // Subsequence-only scores never resolve silently; they become suggestions.
    assert_eq!(
        match_catalog_model(&ids, "ogpt"),
        ModelCatalogMatch::Unknown(vec![model_id("openai/gpt-6-astra"), model_id("openai/gpt-5.6-terra"),])
    );
}
