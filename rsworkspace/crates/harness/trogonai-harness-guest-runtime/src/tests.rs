use futures_util::FutureExt;

use super::*;
use bindings::trogonstack::trogonai::host_tools::ToolError as HostToolError;
use trogonai_harness_contracts::PermissionMode;

#[test]
fn a_restored_session_keeps_every_image_the_envelope_can_decode() {
    let mut images = BTreeMap::new();
    images.insert("a".repeat(64), b"first".to_vec());
    images.insert("b".repeat(64), b"second".to_vec());
    let envelope = encode_session_envelope("the state text", &images, &[]);

    let (state, decoded, notices) = decode_session_envelope(&envelope);

    assert_eq!(state, "the state text");
    assert_eq!(decoded, images);
    assert!(notices.is_empty());
}

#[test]
fn one_corrupt_image_in_a_restored_session_is_a_bounded_notice_not_a_failed_load() {
    let mut images = BTreeMap::new();
    images.insert("a".repeat(64), b"fine".to_vec());
    let envelope = encode_session_envelope("the state text", &images, &[]);
    let mut value: serde_json::Value = serde_json::from_str(&envelope).unwrap();
    value["images"]["b".repeat(64)] = serde_json::Value::String("not valid base64!!".to_owned());
    let corrupted = value.to_string();

    let (state, decoded, notices) = decode_session_envelope(&corrupted);

    assert_eq!(state, "the state text");
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded.get(&"a".repeat(64)), Some(&b"fine".to_vec()));
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, "b".repeat(64));
    assert_eq!(notices[0].reason, "the image bytes were not valid base64");
}

#[test]
fn a_malformed_image_digest_in_a_restored_session_is_a_bounded_notice() {
    let mut value = serde_json::json!({ "state": "the state text", "images": {} });
    value["images"]["not-a-digest"] = serde_json::Value::String(trogonai_harness_text::base64::encode(b"x"));
    let text = value.to_string();

    let (state, decoded, notices) = decode_session_envelope(&text);

    assert_eq!(state, "the state text");
    assert!(decoded.is_empty());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, "not-a-digest");
    assert_eq!(notices[0].reason, "the image digest was malformed");
}

#[test]
fn a_session_written_before_the_envelope_existed_still_decodes() {
    let (state, decoded, notices) = decode_session_envelope("bare durable-state text");

    assert_eq!(state, "bare durable-state text");
    assert!(decoded.is_empty());
    assert!(notices.is_empty());
}

#[test]
fn capping_keeps_the_newest_images_that_fit_and_drops_every_older_one() {
    let ordered = vec![
        ("a".repeat(64), vec![0_u8; 10]),
        ("b".repeat(64), vec![0_u8; 10]),
        ("c".repeat(64), vec![0_u8; 10]),
    ];

    let (kept, dropped) = cap_session_images(ordered.into_iter(), 25);

    assert_eq!(
        kept.keys().cloned().collect::<Vec<_>>(),
        vec!["b".repeat(64), "c".repeat(64)]
    );
    assert_eq!(dropped, vec!["a".repeat(64)]);
}

#[test]
fn capping_does_not_let_a_smaller_older_image_skip_past_a_dropped_newer_one() {
    let ordered = vec![
        ("a".repeat(64), vec![0_u8; 2]),
        ("b".repeat(64), vec![0_u8; 20]),
        ("c".repeat(64), vec![0_u8; 10]),
    ];

    let (kept, dropped) = cap_session_images(ordered.into_iter(), 15);

    assert_eq!(kept.keys().cloned().collect::<Vec<_>>(), vec!["c".repeat(64)]);
    assert_eq!(dropped, vec!["a".repeat(64), "b".repeat(64)]);
}

#[test]
fn the_newest_turns_image_survives_a_session_over_the_image_budget_and_the_older_one_is_noticed() {
    let older = ("a".repeat(64), vec![1_u8; MAX_SESSION_IMAGE_BYTES - 1]);
    let newest = ("b".repeat(64), b"the latest screenshot".to_vec());

    let (kept, dropped) = cap_session_images(vec![older.clone(), newest.clone()].into_iter(), MAX_SESSION_IMAGE_BYTES);
    let envelope = encode_session_envelope("state", &kept, &dropped);
    let (_, decoded, notices) = decode_session_envelope(&envelope);

    assert_eq!(decoded.get(&newest.0), Some(&newest.1));
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, older.0);
    assert_eq!(notices[0].reason, trogonai_harness_images::badge::IMAGE_MISSING_NOTICE);
}

#[test]
fn a_session_envelope_written_by_the_previous_build_still_loads() {
    let kept_digest = "a".repeat(64);
    let dropped_digest = "b".repeat(64);
    let old = serde_json::json!({
            "state": "old state",
            "images": { kept_digest.clone(): trogonai_harness_text::base64::encode(b"bytes"), dropped_digest.clone(): null },
        })
        .to_string();

    let (state, decoded, notices) = decode_session_envelope(&old);

    assert_eq!(state, "old state");
    assert_eq!(decoded.get(&kept_digest), Some(&b"bytes".to_vec()));
    assert_eq!(notices[0].sha256_hex, dropped_digest);
}

#[test]
fn a_single_image_over_the_whole_budget_is_dropped_in_full() {
    let ordered = vec![("a".repeat(64), vec![0_u8; 32])];

    let (kept, dropped) = cap_session_images(ordered.into_iter(), 16);

    assert!(kept.is_empty());
    assert_eq!(dropped, vec!["a".repeat(64)]);
}

#[test]
fn restoring_a_session_whose_envelope_exceeded_the_image_cap_keeps_loading_and_bounds_the_loss() {
    let over_budget = ("a".repeat(64), vec![0_u8; MAX_SESSION_IMAGE_BYTES + 1]);
    let within_budget = ("b".repeat(64), b"a small image".to_vec());
    let ordered = vec![over_budget.clone(), within_budget.clone()];

    let (kept, dropped) = cap_session_images(ordered.into_iter(), MAX_SESSION_IMAGE_BYTES);
    let envelope = encode_session_envelope("the state text", &kept, &dropped);

    // "persisting" is the encode above; "restoring" is the decode below,
    // mirroring exactly what `WitSessionStore::commit` and `::load` do
    // around the host's opaque byte store.
    let (state, decoded, notices) = decode_session_envelope(&envelope);

    // (a) the session load succeeds: the state text comes back intact
    // and decoding never errors, even though one image was dropped.
    assert_eq!(state, "the state text");

    // (b) the over-budget image surfaces the same bounded "missing
    // image" notice the store already uses elsewhere on restore.
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, over_budget.0);
    assert_eq!(notices[0].reason, trogonai_harness_images::badge::IMAGE_MISSING_NOTICE);
    assert!(!decoded.contains_key(&over_budget.0));

    // (c) the image that was within budget restores its exact bytes.
    assert_eq!(decoded.get(&within_budget.0), Some(&within_budget.1));
}

#[test]
fn web_search_reports_the_missing_host_provider() {
    fn ignore_progress(_progress: Progress<'_>) {}

    let provider = UnavailableSearchProvider::default();
    let request = ProviderRequest {
        backend: trogonai_harness_tooling::web_search_contract::SearchBackendId::new("unavailable"),
        query: "component search".to_owned(),
        allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
        budget: trogonai_harness_tooling::web_search_contract::SearchBudget::default(),
        cancel: CancelToken::new(),
    };
    let mut progress = ignore_progress;
    let result = provider
        .execute(request, &mut progress)
        .now_or_never()
        .expect("the unavailable provider answers immediately");

    assert_eq!(result, Err(SearchProviderError::ProviderUnavailable));
}

#[test]
fn host_tool_descriptors_keep_enforcement_and_presentation_metadata() {
    let definition = host_tool_definition(wit_tool::Definition {
        name: "lookup".to_owned(),
        description: "Look up one file".to_owned(),
        input_schema_json: r#"{"type":"object"}"#.to_owned(),
        risk: wit_tool::Risk::ReadOnly,
        approval_policy: wit_tool::ApprovalPolicy::AskOnly,
        permission_target: wit_tool::PermissionTarget::PathExisting,
        requires_approval: true,
        available: false,
        provider_executed: false,
        runs_in_parallel: false,
        execution_policy: None,
        advertised: true,
        guidance: Some("Use exact paths.".to_owned()),
        presentation: wit_tool::Presentation {
            activity: wit_tool::ActivityKind::Listing,
            action_label: "Looking up".to_owned(),
            completed_action_label: "Looked up".to_owned(),
            label_arg_kind: wit_tool::LabelArgKind::Path,
            label_arg_default: "a file".to_owned(),
        },
        file_mutation: None,
    })
    .expect("descriptor");

    assert_eq!(definition.spec.risk, ToolRisk::ReadOnly);
    assert_eq!(definition.spec.permission_target, PermissionTarget::PathExisting);
    assert_eq!(definition.approval_policy, ApprovalPolicy::AskOnly);
    assert!(definition.requires_approval);
    assert!(!definition.available);
    assert!(definition.advertised);
    assert_eq!(definition.guidance.as_deref(), Some("Use exact paths."));
    assert_eq!(
        definition.presentation,
        CallPresentation::new(ToolActivityKind::List)
            .labelled("Looking up", "Looked up")
            .naming(LabelArgKind::Path, "a file")
    );
    assert_eq!(definition.file_mutation, None);
}

#[test]
fn a_declared_file_mutation_crosses_into_the_builtin_contract() {
    let mut written = host_tool_wit_definition("write_file", false);
    written.file_mutation = Some(wit_tool::FileMutation::Write);
    let written = host_tool_definition(written).expect("descriptor");
    assert_eq!(written.file_mutation, Some(HostFileMutation::Write));

    let mut edited = host_tool_wit_definition("edit_file", false);
    edited.file_mutation = Some(wit_tool::FileMutation::Edit);
    let edited = host_tool_definition(edited).expect("descriptor");
    assert_eq!(edited.file_mutation, Some(HostFileMutation::Edit));

    let mut folder = host_tool_wit_definition("create_folder", false);
    folder.file_mutation = Some(wit_tool::FileMutation::CreateDirectory);
    let folder = host_tool_definition(folder).expect("descriptor");
    assert_eq!(folder.file_mutation, Some(HostFileMutation::CreateDirectory));

    let mut removed = host_tool_wit_definition("delete_file", false);
    removed.file_mutation = Some(wit_tool::FileMutation::Remove);
    let removed = host_tool_definition(removed).expect("descriptor");
    assert_eq!(removed.file_mutation, Some(HostFileMutation::Remove));

    let mut moved = host_tool_wit_definition("rename_file", false);
    moved.file_mutation = Some(wit_tool::FileMutation::Rename);
    let moved = host_tool_definition(moved).expect("descriptor");
    assert_eq!(moved.file_mutation, Some(HostFileMutation::Rename));

    let mut copied = host_tool_wit_definition("copy_file", false);
    copied.file_mutation = Some(wit_tool::FileMutation::Copy);
    let copied = host_tool_definition(copied).expect("descriptor");
    assert_eq!(copied.file_mutation, Some(HostFileMutation::Copy));
}

#[test]
fn a_host_tool_named_write_file_without_a_declared_mutation_stays_ordinary() {
    let definition = host_tool_wit_definition("write_file", false);
    let definition = host_tool_definition(definition).expect("descriptor");
    assert_eq!(definition.file_mutation, None);
}

fn host_tool_wit_definition(
    name: &str,
    provider_executed: bool,
) -> bindings::trogonstack::trogonai_tool::types::Definition {
    wit_tool::Definition {
        name: name.to_owned(),
        description: "a tool".to_owned(),
        input_schema_json: r#"{"type":"object"}"#.to_owned(),
        risk: wit_tool::Risk::ReadOnly,
        approval_policy: wit_tool::ApprovalPolicy::Standard,
        permission_target: wit_tool::PermissionTarget::ToolName,
        requires_approval: !provider_executed,
        available: true,
        provider_executed,
        runs_in_parallel: false,
        execution_policy: None,
        advertised: true,
        guidance: None,
        presentation: wit_tool::Presentation {
            activity: wit_tool::ActivityKind::Command,
            action_label: "Running".to_owned(),
            completed_action_label: "Ran".to_owned(),
            label_arg_kind: wit_tool::LabelArgKind::None,
            label_arg_default: String::new(),
        },
        file_mutation: None,
    }
}

#[test]
fn wit_host_policy_defaults_are_serial_and_non_replayable() {
    let definition = host_tool_definition(host_tool_wit_definition("lookup", false)).unwrap();
    assert_eq!(definition.execution_policy.concurrency(), HostToolConcurrency::Serial);
    assert_eq!(definition.execution_policy.replay(), HostToolReplayPolicy::Never);
}

#[test]
fn wit_host_policy_validates_capacity_effects_and_replay() {
    for capacity in [0, 2, 65] {
        let mut definition = host_tool_wit_definition("lookup", false);
        definition.execution_policy = Some(wit_tool::HostExecutionPolicy {
            effect: wit_tool::HostEffect::ReadOnly,
            concurrency: Some(wit_tool::HostConcurrency::BoundedRead(capacity)),
            replay: wit_tool::HostReplayPolicy::Idempotent,
        });
        let parsed = host_tool_definition(definition);
        if capacity == 2 {
            let policy = parsed.unwrap().execution_policy;
            assert!(matches!(policy.concurrency(), HostToolConcurrency::BoundedRead(capacity) if capacity.get() == 2));
            assert_eq!(policy.replay(), HostToolReplayPolicy::Idempotent);
        } else {
            assert!(parsed.is_none());
        }
    }
    let mut definition = host_tool_wit_definition("write", false);
    definition.execution_policy = Some(wit_tool::HostExecutionPolicy {
        effect: wit_tool::HostEffect::Write,
        concurrency: Some(wit_tool::HostConcurrency::BoundedRead(2)),
        replay: wit_tool::HostReplayPolicy::Never,
    });
    assert!(host_tool_definition(definition).is_none());
}

#[test]
fn wit_host_policy_without_concurrency_takes_the_host_default() {
    let cases = [
        (
            wit_tool::HostEffect::ReadOnly,
            wit_tool::HostReplayPolicy::Idempotent,
            None,
            HostToolConcurrency::BoundedRead(ToolConcurrencyCapacity::default()),
        ),
        (
            wit_tool::HostEffect::ReadOnly,
            wit_tool::HostReplayPolicy::Never,
            None,
            HostToolConcurrency::Serial,
        ),
        (
            wit_tool::HostEffect::Write,
            wit_tool::HostReplayPolicy::Idempotent,
            None,
            HostToolConcurrency::Serial,
        ),
        (
            wit_tool::HostEffect::ReadOnly,
            wit_tool::HostReplayPolicy::Idempotent,
            Some(wit_tool::HostConcurrency::Serial),
            HostToolConcurrency::Serial,
        ),
    ];
    for (effect, replay, concurrency, expected) in cases {
        let mut definition = host_tool_wit_definition("lookup", false);
        definition.execution_policy = Some(wit_tool::HostExecutionPolicy {
            effect,
            concurrency,
            replay,
        });
        let policy = host_tool_definition(definition).unwrap().execution_policy;
        assert_eq!(policy.concurrency(), expected);
    }
}

#[test]
fn an_unknown_provider_tool_descriptor_is_rejected_before_registration() {
    let definitions = vec![host_tool_wit_definition("mystery_search", true)]
        .into_iter()
        .map(host_tool_definition)
        .collect::<Option<Vec<_>>>()
        .expect("every definition maps");

    let error = trogonai_harness_tooling::split_host_definitions(definitions).expect_err("an unsupported tool");

    assert!(matches!(
        error,
        trogonai_harness_tooling::ProviderToolSplitError::UnknownProviderTool(_)
    ));
}

#[test]
fn a_name_claimed_by_both_a_host_and_a_provider_definition_is_rejected() {
    let definitions = vec![
        host_tool_wit_definition("web_search", false),
        host_tool_wit_definition("web_search", true),
    ]
    .into_iter()
    .map(host_tool_definition)
    .collect::<Option<Vec<_>>>()
    .expect("every definition maps");

    let error =
        trogonai_harness_tooling::split_host_definitions(definitions).expect_err("a name claimed by both groups");

    assert!(matches!(
        error,
        trogonai_harness_tooling::ProviderToolSplitError::MixedHostAndProviderTool(name)
            if name == "web_search"
    ));
}

#[test]
fn a_canonical_web_search_descriptor_splits_cleanly_from_ordinary_host_tools() {
    let definitions = vec![
        host_tool_wit_definition("lookup", false),
        host_tool_wit_definition("web_search", true),
    ]
    .into_iter()
    .map(host_tool_definition)
    .collect::<Option<Vec<_>>>()
    .expect("every definition maps");

    let split = trogonai_harness_tooling::split_host_definitions(definitions).expect("a clean split");

    assert_eq!(split.host.len(), 1);
    assert_eq!(split.host[0].spec.name.as_str(), "lookup");
    assert_eq!(split.provider.len(), 1);
    assert_eq!(
        split.provider[0].name(),
        trogonai_harness_tooling::ProviderToolName::WebSearch
    );
}

#[test]
fn every_host_refusal_keeps_its_category() {
    let name = ToolName::new("lookup").expect("tool name");
    assert!(matches!(
        host_tool_error(&name, HostToolError::Unavailable),
        ToolError::Unsupported(_)
    ));
    assert!(matches!(
        host_tool_error(&name, HostToolError::InvalidRequest),
        ToolError::InvalidArguments(_)
    ));
    assert!(matches!(
        host_tool_error(&name, HostToolError::Denied),
        ToolError::Denied(_)
    ));
    assert!(matches!(
        host_tool_error(&name, HostToolError::Cancelled),
        ToolError::Cancelled
    ));
    assert!(matches!(
        host_tool_error(&name, HostToolError::Deadline),
        ToolError::Failed(message) if message.contains("deadline")
    ));
    assert!(matches!(
        host_tool_error(&name, HostToolError::Failed),
        ToolError::Failed(_)
    ));
}

#[test]
fn host_images_keep_their_bytes_and_media_type() {
    let (text, images, fragments) = rich_content(vec![
        RichContent::Text("screenshot".to_owned()),
        RichContent::Image(bindings::trogonstack::trogonai::host_tools::ImageContent {
            media_type: "image/png".to_owned(),
            data: vec![0, 1, 2, 255],
            alt: Some("terminal screenshot".to_owned()),
        }),
    ])
    .expect("valid rich content");

    assert_eq!(text, "screenshot\nterminal screenshot");
    assert_eq!(images.len(), 1);
    assert!(fragments.is_empty());
    assert_eq!(images[0].mime_type, "image/png");
    assert_eq!(
        trogonai_harness_text::base64::decode(&images[0].data),
        Ok(vec![0, 1, 2, 255])
    );
}

#[test]
fn host_json_and_resources_keep_their_typed_boundaries() {
    let (_, _, fragments) = rich_content(vec![
        RichContent::Json(r#"{"rows":[1,2]}"#.to_owned()),
        RichContent::LinkedResource(bindings::trogonstack::trogonai::host_tools::ResourceContent {
            uri: "file:///report.json".to_owned(),
            media_type: Some("application/json".to_owned()),
            text: Some("report".to_owned()),
        }),
    ])
    .expect("valid rich content");

    assert!(matches!(
        &fragments[0],
        ToolOutputFragment::Json(value) if value.value()["rows"][1] == 2
    ));
    assert!(matches!(
        &fragments[1],
        ToolOutputFragment::LinkedResource(resource)
            if resource.uri() == "file:///report.json"
                && resource.media_type() == Some("application/json")
                && resource.text() == Some("report")
    ));
}

#[test]
fn host_read_evidence_and_usage_convert_without_metadata_conventions() {
    let read = file_read(wit_tool::FileRead {
        path: "src/lib.rs".to_owned(),
        modified_unix_millis: Some(7),
        content_hash: wit_tool::ContentHash { sha256: vec![3; 32] },
    })
    .expect("valid read evidence");
    let usage = tool_usage(wit_tool::ToolUsage {
        input_tokens: Some(11),
        output_tokens: Some(5),
        web_search_requests: 2,
    });

    assert_eq!(read.path, PathBuf::from("src/lib.rs"));
    assert_eq!(read.modified, Some(SystemTime::UNIX_EPOCH + Duration::from_millis(7)));
    assert_eq!(read.content_hash, ContentHash::from_bytes([3; 32]));
    assert_eq!(usage.input_tokens, 11);
    assert_eq!(usage.web_search_requests, 2);
}

#[test]
fn a_body_that_completed_cleanly_ends_without_an_error() {
    assert_eq!(body_completion_error::<()>(Ok(None)), None);
    assert_eq!(body_completion_error(Ok(Some(()))), None);
}

#[test]
fn a_body_whose_connection_failed_partway_ends_with_a_typed_error() {
    assert_eq!(
        body_completion_error::<()>(Err(WasiHttpError::ConnectionReadTimeout)),
        Some(HttpError::Timeout)
    );
    assert!(matches!(
        body_completion_error::<()>(Err(WasiHttpError::ConnectionTerminated)),
        Some(HttpError::Transport {
            possibly_delivered: true,
            ..
        })
    ));
}

#[test]
fn a_request_body_the_host_took_whole_is_transmitted() {
    assert_eq!(request_transmission(0, Ok(())), Ok(()));
}

#[test]
fn a_request_body_whose_transmission_timed_out_is_a_timeout() {
    assert_eq!(
        request_transmission(0, Err(WasiHttpError::ConnectionWriteTimeout)),
        Err(HttpError::Timeout)
    );
    assert_eq!(
        request_transmission(12, Err(WasiHttpError::ConnectionTimeout)),
        Err(HttpError::Timeout)
    );
}

#[test]
fn a_request_body_whose_connection_failed_may_have_reached_the_server() {
    for failure in [
        WasiHttpError::ConnectionTerminated,
        WasiHttpError::HttpRequestBodySize(Some(4096)),
        WasiHttpError::HttpProtocolError,
    ] {
        assert!(
            matches!(
                request_transmission(0, Err(failure.clone())),
                Err(HttpError::Transport {
                    possibly_delivered: true,
                    ..
                })
            ),
            "{failure:?}"
        );
    }
}

#[test]
fn a_request_body_the_host_stopped_taking_without_a_word_is_a_transport_failure() {
    let Err(HttpError::Transport {
        message,
        possibly_delivered,
    }) = request_transmission(512, Ok(()))
    else {
        panic!("a body left half written was not refused");
    };
    assert!(possibly_delivered);
    assert!(message.contains("512 bytes unwritten"), "{message}");
}

#[test]
fn default_configuration_selects_the_builtin_model() {
    assert_eq!(
        parse_default_model(None).expect("default model").as_str(),
        DEFAULT_MODEL
    );
}

#[test]
fn configuration_can_override_the_default_model() {
    assert_eq!(
        parse_default_model(Some(br#"{"defaultModel":"openai/gpt-5"}"#))
            .expect("configured model")
            .as_str(),
        "openai/gpt-5"
    );
}

#[test]
fn omitted_model_preferences_ask_for_nothing() {
    assert_eq!(
        parse_model_preferences(None).expect("no configuration"),
        trogonai_harness_acp::embedding::ModelPreferences::default()
    );
    assert_eq!(
        parse_model_preferences(Some(br#"{"defaultModel":"openai/gpt-5","fast":false}"#)).expect("defaults"),
        trogonai_harness_acp::embedding::ModelPreferences::default()
    );
}

#[test]
fn configuration_names_an_effort_and_fast_mode() {
    let preferences =
        parse_model_preferences(Some(br#"{"reasoningEffort":"high","fast":true}"#)).expect("typed preferences");
    assert_eq!(preferences.effort.label(), "high");
    assert_eq!(preferences.fast, trogonai_harness_acp::embedding::FastModeChoice::On);
}

#[test]
fn mistyped_model_preferences_are_invalid_configuration() {
    for raw in [
        &br#"{"reasoningEffort":3}"#[..],
        br#"{"reasoningEffort":""}"#,
        br#"{"fast":"yes"}"#,
    ] {
        assert!(matches!(
            parse_model_preferences(Some(raw)),
            Err(RuntimeError::InvalidConfiguration)
        ));
    }
}

#[test]
fn configuration_carries_ordered_permission_rules() {
    assert!(
        parse_permission_rules(&serde_json::json!({"defaultModel":"openai/gpt-5"}))
            .expect("no rules")
            .is_none()
    );
    let rules = parse_permission_rules(&serde_json::json!({"permissionRules":[
        {"permission":"edit","pattern":"*","action":"allow"},
        {"permission":"edit","pattern":"secrets/**","action":"deny"},
    ]}))
    .expect("valid rules")
    .expect("rules present");
    assert_eq!(
        rules.rules(),
        [
            trogonai_harness_permissions::PermissionRule::new(
                "edit",
                "*",
                trogonai_harness_contracts::PermissionAction::Allow
            ),
            trogonai_harness_permissions::PermissionRule::new(
                "edit",
                "secrets/**",
                trogonai_harness_contracts::PermissionAction::Deny
            ),
        ]
    );
}

#[test]
fn configuration_carries_a_permission_mode_and_refuses_one_it_cannot_name() {
    assert_eq!(
        parse_permission_mode(&serde_json::json!({"defaultModel":"openai/gpt-5"})).expect("absent mode"),
        None
    );
    for (raw, mode) in [
        ("ask", PermissionMode::Ask),
        ("auto", PermissionMode::Auto),
        ("yolo", PermissionMode::Yolo),
        ("full-access", PermissionMode::Yolo),
    ] {
        assert_eq!(
            parse_permission_mode(&serde_json::json!({"permissionMode": raw})).expect("a mode"),
            Some(mode),
            "{raw}"
        );
    }
    for raw in [serde_json::json!("everything"), serde_json::json!(true)] {
        assert!(
            parse_permission_mode(&serde_json::json!({"permissionMode": raw})).is_err(),
            "{raw}"
        );
    }
}

#[test]
fn a_runtime_configuration_document_states_the_permission_mode_for_every_world() {
    assert_eq!(configured_permission_mode(None), Ok(None));
    assert_eq!(
        configured_permission_mode(Some(br#"{"defaultModel":"openai/gpt-5"}"#)),
        Ok(None)
    );
    assert_eq!(
        configured_permission_mode(Some(br#"{"defaultModel":"openai/gpt-5","permissionMode":"ask"}"#)),
        Ok(Some(PermissionMode::Ask))
    );
    assert_eq!(
        configured_permission_mode(Some(br#"{"permissionMode":"everything"}"#)),
        Err(RuntimeError::InvalidConfiguration)
    );
}

#[test]
fn a_runtime_configuration_document_states_the_permission_rules_for_every_world() {
    assert!(matches!(configured_permission_rules(None), Ok(None)));
    assert!(matches!(
        configured_permission_rules(Some(br#"{"defaultModel":"openai/gpt-5"}"#)),
        Ok(None)
    ));
    let rules = configured_permission_rules(Some(
        br#"{"permissionRules":[{"permission":"edit","pattern":"secrets/**","action":"deny"}]}"#,
    ))
    .expect("well-formed rules")
    .expect("stated rules");
    assert_eq!(rules.rules().len(), 1);
    assert!(matches!(
        configured_permission_rules(Some(br#"{"permissionRules":[{"permission":"edit"}]}"#)),
        Err(RuntimeError::InvalidConfiguration)
    ));
}

#[test]
fn mistyped_permission_rules_are_invalid_configuration() {
    for raw in [
        serde_json::json!({"permissionRules":{"edit":"allow"}}),
        serde_json::json!({"permissionRules":[{"permission":"edit","pattern":"*","action":"maybe"}]}),
        serde_json::json!({"permissionRules":[{"permission":"","pattern":"*","action":"deny"}]}),
        serde_json::json!({"permissionRules":[{"permission":"edit","pattern":" ","action":"deny"}]}),
        serde_json::json!({"permissionRules":[{"permission":"edit","action":"deny"}]}),
    ] {
        assert!(
            matches!(parse_permission_rules(&raw), Err(RuntimeError::InvalidConfiguration)),
            "{raw}"
        );
    }
}

#[test]
fn revision_encoding_round_trips_opaque_bytes() {
    let revision = [0, 1, 15, 16, 127, 255];
    assert_eq!(
        hex_decode(&trogonai_harness_types::hex::encode(&revision)).expect("encoded revision"),
        revision
    );
}

#[test]
fn url_split_preserves_path_and_query() {
    let (_, authority, path) = split_url("https://example.test/v1/chat?stream=true").expect("valid URL");
    assert_eq!(authority, "example.test");
    assert_eq!(path, "/v1/chat?stream=true");
}

#[test]
fn prompt_history_keeps_only_text_blocks() {
    let params = serde_json::json!({
        "prompt": [
            {"type": "text", "text": "first"},
            {"type": "image", "data": "ignored"},
            {"type": "text", "text": "second"}
        ]
    });
    assert_eq!(prompt_text(&params).as_deref(), Some("first\nsecond"));
}
