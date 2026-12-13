//! Provider request projections retain canonical tool evidence and describe withheld images.

#![allow(clippy::panic, clippy::unwrap_used)]

use trogonai_harness_agent::attempt_request::{AttemptRequest, AttemptRequestInput};
use trogonai_harness_agent::loop_state::{StepOpening, TurnLoopStart, TurnLoopState};
use trogonai_harness_agent::prompt_context::GatewayRequestMessages;
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use trogonai_harness_agent::runtime_config::{GatewayTarget, RuntimeConfig};
use trogonai_harness_agent::vision::VisionRoute;
use trogonai_harness_agent::vision::projection::{RequestProjectionInput, project_request};
use trogonai_harness_gateway::capabilities::ImageInputSupport;
use trogonai_harness_gateway::capabilities::{Capabilities, GatewayMetadata, ModelFeatures};
use trogonai_harness_host::{CancelToken, TraceContext};
use trogonai_harness_types::chat::{ToolCall, ToolStatus};
use trogonai_harness_types::lifecycle_id::{StepId, ToolPresentationGroupId};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::tool_image::ToolImage;
use trogonai_harness_types::{Message, ToolCallId, ToolName};
use trogonai_harness_types::{ModelId, TurnId};

#[test]
fn non_native_tool_image_is_withheld_with_actionable_guidance() {
    let call_id = ToolCallId::new("image-read").unwrap();
    let name = ToolName::new("read_file").unwrap();
    let messages = vec![
        Message::user("inspect this file"),
        Message::assistant(
            None,
            vec![ToolCall::local(call_id.clone(), name.clone(), "{}".to_owned())],
        ),
        Message::tool_result(call_id, name, "image attached", ToolStatus::Success).remembering(
            ToolResultMemory::inline(1, 1, false).carrying(vec![ToolImage {
                data: "AAAA".to_owned(),
                mime_type: "image/png".to_owned(),
            }]),
        ),
    ];
    let projected = project_request(RequestProjectionInput {
        messages: &messages,
        current_user_message_index: 0,
        authorized_image_catalog: &[],
        prompt_has_attachments: false,
        images_pending: false,
        provider_image_support: trogonai_harness_gateway::capabilities::ImageInputSupport::NonNative,
        tool_result_text_limit: 64 * 1024,
        vision_tool_registered: false,
        forbids_tool_calls: false,
    })
    .unwrap();
    let result = &projected.messages()[2];
    assert!(
        result.memory().unwrap().images().is_empty(),
        "text-only request must withhold tool image bytes"
    );
    assert!(
        result.content().unwrap().contains("not sent"),
        "model must know its tool image was withheld"
    );
    assert_eq!(messages[2].memory().unwrap().images().len(), 1);
}

fn tool_images(status: ToolStatus) -> Vec<Message> {
    let name = ToolName::new("read_file").unwrap();
    let ids = [ToolCallId::new("one").unwrap(), ToolCallId::new("two").unwrap()];
    let calls = ids
        .iter()
        .map(|id| ToolCall::local(id.clone(), name.clone(), "{}".to_owned()))
        .collect();
    let mut messages = vec![Message::user("inspect"), Message::assistant(None, calls)];
    for id in ids {
        messages.push(
            Message::tool_result(id, name.clone(), "évidence".repeat(50), status).remembering(
                ToolResultMemory::inline(450, 450, false)
                    .saving_images("saved-image")
                    .carrying(vec![ToolImage {
                        data: "AAAA".to_owned(),
                        mime_type: "image/png".to_owned(),
                    }]),
            ),
        );
    }
    messages
}

#[test]
fn projected_tool_images_distinguish_capabilities_and_keep_parallel_results_contiguous() {
    let messages = tool_images(ToolStatus::Success);
    for support in [
        ImageInputSupport::Native,
        ImageInputSupport::NonNative,
        ImageInputSupport::Unknown,
    ] {
        for registered in [true, false] {
            let projected = project_request(RequestProjectionInput {
                messages: &messages,
                current_user_message_index: 0,
                authorized_image_catalog: &[],
                prompt_has_attachments: false,
                images_pending: false,
                provider_image_support: support,
                tool_result_text_limit: 256,
                vision_tool_registered: registered,
                forbids_tool_calls: false,
            })
            .unwrap();
            assert_eq!(projected.messages().len(), messages.len());
            for (original, view) in messages[2..].iter().zip(&projected.messages()[2..]) {
                let Message::ToolResult {
                    tool_call_id: original_id,
                    ..
                } = original
                else {
                    panic!("original tool result")
                };
                let Message::ToolResult {
                    tool_call_id: view_id, ..
                } = view
                else {
                    panic!("projected tool result")
                };
                assert_eq!(view_id, original_id);
                assert_eq!(
                    view.memory().unwrap().images().len(),
                    usize::from(support == ImageInputSupport::Native)
                );
                assert_eq!(original.memory().unwrap().images()[0].data, "AAAA");
            }
            if support == ImageInputSupport::Native {
                assert_eq!(projected.route(), VisionRoute::NativeImages);
                assert_eq!(projected.messages(), messages);
            } else {
                assert_eq!(projected.route(), VisionRoute::TextOnly);
                let notice = projected.messages()[2].content().unwrap();
                assert!(notice.len() <= 256);
                assert!(notice.contains("no authorized Vision catalog IDs"));
                assert_eq!(notice.contains("unconfirmed"), support == ImageInputSupport::Unknown);
                assert_eq!(
                    projected
                        .messages()
                        .iter()
                        .filter(|m| m.content().is_some_and(|s| s.contains("Tool images were not sent")))
                        .count(),
                    1
                );
                assert!(projected.messages()[2].memory().unwrap().was_truncated());
            }
        }
    }
}

#[test]
fn denied_images_stay_withheld_even_when_native_support_is_confirmed() {
    let messages = tool_images(ToolStatus::Denied);
    for support in [
        ImageInputSupport::Native,
        ImageInputSupport::NonNative,
        ImageInputSupport::Unknown,
    ] {
        let projected = project_request(RequestProjectionInput {
            messages: &messages,
            current_user_message_index: 0,
            authorized_image_catalog: &[],
            prompt_has_attachments: false,
            images_pending: false,
            provider_image_support: support,
            tool_result_text_limit: 256,
            vision_tool_registered: false,
            forbids_tool_calls: true,
        })
        .unwrap();
        assert!(
            projected.messages()[2..]
                .iter()
                .all(|m| m.memory().unwrap().images().is_empty())
        );
        assert!(messages[2..].iter().all(|m| !m.memory().unwrap().images().is_empty()));
    }
}

#[test]
fn production_attempt_preserves_canonical_tool_image_bytes_for_recovery() {
    let model = ModelId::new("catalog/text-only").unwrap();
    let job = QueuedPrompt::new(
        "inspect",
        PromptRoute {
            model: model.clone(),
            authorization: trogonai_harness_types::gateway::Credential::new("fixture")
                .unwrap()
                .into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        },
    );
    let config = RuntimeConfig::new(
        GatewayTarget::new(trogonai_harness_gateway::ChatUrl::default(), 3),
        CancelToken::new(),
    );
    let state = TurnLoopState::begin(TurnLoopStart {
        config: &config,
        job: &job,
        context_enabled: false,
        turn_context: TraceContext::new(),
        stable_prefix: &[],
        history_messages: &[],
        project_notes: None,
    })
    .unwrap();
    let source = tool_images(ToolStatus::Success);
    let request = AttemptRequest::prepare(AttemptRequestInput {
        config: &config,
        job: &job,
        state: &state,
        capabilities: &Capabilities::resolve(model.as_str(), Some(&GatewayMetadata::default())),
        opening: StepOpening {
            context: TraceContext::new(),
            presentation_group: ToolPresentationGroupId::new(TurnId::new(1), StepId::new(1)),
            last_word: None,
        },
        messages: GatewayRequestMessages::build(&[], &[], &[], source[0].clone(), &source[1..]),
        checkpoint_assistant_source: "",
        vision_tool_registered: false,
        offered_tools: Vec::new(),
        registry: &trogonai_harness_tooling::Registry::new(),
    })
    .unwrap();
    assert!(request.messages()[2].memory().unwrap().images().is_empty());
    assert!(request.messages()[2].content().unwrap().contains("not sent"));
    let settled = request.settled_by(model, None);
    assert_eq!(settled.recovery_source_messages, source);
}

#[test]
fn bounded_projection_keeps_utf8_valid_and_never_requires_an_unregistered_vision_tool() {
    let messages = tool_images(ToolStatus::Success);
    for limit in [0, 1, 17, 193, 220, 255] {
        let projected = project_request(RequestProjectionInput {
            messages: &messages,
            current_user_message_index: 0,
            authorized_image_catalog: &[],
            prompt_has_attachments: false,
            images_pending: true,
            provider_image_support: ImageInputSupport::Unknown,
            tool_result_text_limit: limit,
            vision_tool_registered: false,
            forbids_tool_calls: false,
        })
        .unwrap();
        assert!(projected.messages()[2].content().unwrap().len() <= limit);
        assert_eq!(
            projected.mode(),
            trogonai_harness_contracts::provider::VisionMode::Unavailable
        );
        assert!(projected.messages()[2].memory().unwrap().images().is_empty());
    }
}

#[test]
fn vision_only_catalog_model_receives_tool_images_inline() {
    let capabilities = Capabilities::default().merge(Some(&GatewayMetadata {
        features: ModelFeatures {
            vision: true,
            file_input: false,
            ..ModelFeatures::default()
        },
        ..GatewayMetadata::default()
    }));
    let messages = tool_images(ToolStatus::Success);
    let projected = project_request(RequestProjectionInput {
        messages: &messages,
        current_user_message_index: 0,
        authorized_image_catalog: &[],
        prompt_has_attachments: false,
        images_pending: false,
        provider_image_support: capabilities.image_input_support(),
        tool_result_text_limit: 256,
        vision_tool_registered: false,
        forbids_tool_calls: false,
    })
    .unwrap();
    assert_eq!(projected.route(), VisionRoute::NativeImages);
    assert_eq!(projected.messages(), messages);
    assert!(
        projected
            .messages()
            .iter()
            .all(|m| !m.content().is_some_and(|s| s.contains("not sent")))
    );
}
