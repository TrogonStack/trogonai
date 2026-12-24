#[test]
fn providers_without_host_premium_metadata_report_unknown() {
    struct Undescribed;

    #[async_trait]
    impl StreamProvider for Undescribed {
        async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
            Err(ProviderError::Cancelled)
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(Vec::new())
        }
    }

    let provider: &dyn StreamProvider = &Undescribed;
    let capability = futures_executor::block_on(provider.premium_latency_capability(
        &ModelId::new("openai/gpt-6-astra").unwrap(),
        &trogonai_harness_types::ProviderRouting::gateway_default(),
    ))
    .unwrap();
    assert_eq!(
        capability,
        trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown
    );
}

fn attachment(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/tmp/shot-{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: Some(format!("/tmp/snapshots/image-{id}.bin")),
        snapshot_sha256: None,
    }
}

fn bytes(marker: u8) -> VerifiedSnapshot {
    VerifiedSnapshot::from_admitted(vec![marker], "image/png")
}

fn showing(attachments: Vec<ImageAttachment>) -> Message {
    Message::User {
        content: "look".to_owned(),
        images: attachments,
    }
}

#[test]
fn held_bytes_follow_their_attachment_to_wherever_its_message_sits() {
    let mut held = VerifiedAttachments::none();
    held.hold(attachment(1), bytes(1));
    held.hold(attachment(2), bytes(2));

    let messages = vec![
        Message::system("rules"),
        showing(vec![attachment(2)]),
        Message::assistant(Some("seen".to_owned()), Vec::new()),
        showing(vec![attachment(1)]),
    ];
    let images = held.on(&messages);

    assert_eq!(images.message_indexes().collect::<Vec<_>>(), vec![1, 3]);
    assert_eq!(images.for_message(1), &[bytes(2)]);
    assert_eq!(images.for_message(3), &[bytes(1)]);
}

#[test]
fn a_message_missing_bytes_for_any_of_its_attachments_is_given_none() {
    let mut held = VerifiedAttachments::none();
    held.hold(attachment(1), bytes(1));

    let images = held.on(&[showing(vec![attachment(1), attachment(2)])]);

    assert!(images.is_empty());
    assert_eq!(images.message_indexes().count(), 0);
}

#[test]
fn holding_an_attachment_again_replaces_its_bytes() {
    let mut held = VerifiedAttachments::none();
    held.hold(attachment(1), bytes(1));
    held.hold(attachment(1), bytes(9));

    assert_eq!(held.for_attachment(&attachment(1)), Some(&bytes(9)));
    held.retain(|attachment| attachment.id != 1);
    assert!(held.is_empty());
}

#[test]
fn system_instructions_may_not_share_the_conversation_lane() {
    let instructions = vec![Message::system("rules")];
    let messages = vec![Message::user("hello")];
    assert!(validate_prompt_lanes(&instructions, &messages).is_ok());

    let mixed = vec![Message::system("rules"), Message::user("hello")];
    assert!(validate_prompt_lanes(&[], &mixed).is_err());
}

#[test]
fn instructions_must_be_plain_system_text() {
    assert!(validate_prompt_lanes(&[Message::user("not trusted")], &[]).is_err());
    assert!(validate_prompt_lanes(&[Message::permission_feedback("yes")], &[]).is_err());
}

#[test]
fn request_data_rejects_mixed_lanes_before_encoding() {
    let data = RequestData {
        model: ModelId::new("test").expect("a model id"),
        instructions: vec![Message::system("rules")],
        messages: vec![Message::system("sneaked in")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    };
    assert!(data.validate_prompt().is_err());
}

#[test]
fn tool_selection_finds_a_registered_tool_by_name() {
    let read = ToolSpec {
        name: ToolName::new("read_file").expect("a tool name"),
        description: "Read".into(),
        input_schema: serde_json::json!({}),
        risk: crate::tool::ToolRisk::ReadOnly,
        permission_target: crate::tool::PermissionTarget::default(),
        permission_category: None,
    };
    let selection = ToolSelection {
        advertised: vec![read.clone()],
        ..ToolSelection::default()
    };
    assert_eq!(selection.advertised_function(&read.name), Some(&read));
}

#[test]
fn a_tool_choice_round_trips_through_the_label_it_is_configured_by() {
    for choice in [ToolChoice::Auto, ToolChoice::None, ToolChoice::Required] {
        assert_eq!(choice.label().parse(), Ok(choice.clone()));
    }
    assert_eq!("AUTO".parse(), Ok(ToolChoice::Auto));

    let named = ToolChoice::Named(ToolName::new("read_file").expect("a tool name"));
    assert_eq!(named.label(), "read_file");
    assert_eq!(
        named.label().parse::<ToolChoice>(),
        Err(UnknownToolChoiceError("read_file".to_owned())),
    );
}

use trogonai_harness_types::{FinishReason, ToolName};

use super::*;

#[test]
fn a_request_that_may_already_have_been_served_is_not_resent() {
    let served = ProviderError::Transport {
        message: "reset".into(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::TransportInterrupted,
            delivery: Delivery::PossiblySent,
        },
    };
    assert!(!served.is_retryable());

    let never_left = ProviderError::Transport {
        message: "refused".into(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::TransportInterrupted,
            delivery: Delivery::DefinitelyUnsent,
        },
    };
    assert!(never_left.is_retryable());
}

#[test]
fn how_a_request_was_interrupted_does_not_decide_whether_it_is_resent() {
    for cause in [
        NetworkFailureCause::TransportInterrupted,
        NetworkFailureCause::SystemResumed,
        NetworkFailureCause::ConnectivityLost,
        NetworkFailureCause::StreamStalled,
    ] {
        assert!(
            NetworkFailure {
                cause,
                delivery: Delivery::DefinitelyUnsent,
            }
            .is_retry_safe()
        );
        assert!(
            !NetworkFailure {
                cause,
                delivery: Delivery::PossiblySent,
            }
            .is_retry_safe()
        );
    }
}

#[test]
fn a_request_that_negotiates_nothing_asks_the_provider_for_nothing() {
    let options = RequestOptions::default();
    assert_eq!(options.vision, VisionMode::Unavailable);
    assert_eq!(options.retries, AttemptOwner::Transport);
    assert_eq!(options.max_output_tokens, None);
    assert_eq!(options.deadline, None);
    assert!(options.response_format.is_none());
}

#[test]
fn a_transport_that_must_not_retry_says_so_on_the_request_it_is_given() {
    let options = RequestOptions {
        retries: AttemptOwner::Agent,
        ..RequestOptions::default()
    };
    assert_ne!(
        options.retries,
        AttemptOwner::default(),
        "an agent-owned attempt is indistinguishable from a transport-owned one"
    );
}

#[test]
fn auth_failures_are_not_retried() {
    assert!(!ProviderError::Unauthorized("bad key".into()).is_retryable());
}

#[test]
fn tool_calls_are_required_to_continue() {
    let outcome = TurnOutcome {
        finish_reason: Some(FinishReason::ToolCalls),
        ..TurnOutcome::default()
    };
    assert!(!outcome.wants_tool_dispatch(), "no calls means nothing to run");
}
