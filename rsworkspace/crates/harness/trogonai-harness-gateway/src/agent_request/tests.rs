use super::*;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use trogonai_harness_contracts::provider::{RequestOptions, StructuredResponseFormat, VerifiedImages};
use trogonai_harness_contracts::tool::{PermissionTarget, ToolRisk};
use trogonai_harness_images::VerifiedSnapshot;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{ImageAttachment, ModelId, ToolName};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbody";

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("a name"),
        description: format!("the {name} tool"),
        input_schema: json!({ "type": "object" }),
        risk: ToolRisk::ReadOnly,
        permission_target: PermissionTarget::default(),
        permission_category: None,
    }
}

fn turn(model: &str) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new(model).expect("a model"),
        messages: vec![Message::User {
            content: "question".to_owned(),
            images: Vec::new(),
        }],
        tools: vec![spec("read_file")],
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn seeing(mode: VisionMode) -> ProviderRequest {
    let mut request = turn("anthropic/claude-opus-4.8");
    request.options.vision = mode;
    request
}

fn snapshot() -> VerifiedSnapshot {
    let attachment = ImageAttachment {
        id: 1,
        path: "/tmp/shot-1.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("/tmp/snapshots/image-1.bin".to_owned()),
        snapshot_sha256: Some(Sha256::digest(PNG).iter().map(|byte| format!("{byte:02x}")).collect()),
    };
    VerifiedSnapshot::verify(&attachment, PNG.to_vec()).expect("bytes that match their record")
}

fn parsed(request: &ProviderRequest, vision: Option<&ToolSpec>) -> Value {
    serde_json::from_str(&agent_request_body(request, vision).expect("a body")).expect("json")
}

fn advertised(body: &Value) -> Vec<&str> {
    body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("a name"))
        .collect()
}

#[test]
fn a_turn_that_cannot_see_advertises_what_it_was_given_and_nothing_more() {
    let body = parsed(&seeing(VisionMode::Unavailable), Some(&spec("vision")));

    assert_eq!(advertised(&body), ["read_file"]);
    assert_eq!(body["toolChoice"]["type"], "auto");
}

#[test]
fn a_turn_that_may_look_is_offered_the_vision_tool_alongside_the_rest() {
    let body = parsed(&seeing(VisionMode::Optional), Some(&spec("vision")));

    assert_eq!(advertised(&body), ["read_file", "vision"]);
    assert_eq!(body["toolChoice"]["type"], "auto");
}

#[test]
fn a_turn_that_is_only_about_its_images_advertises_vision_and_must_call_it() {
    let body = parsed(&seeing(VisionMode::Required), Some(&spec("vision")));

    assert_eq!(advertised(&body), ["vision"]);
    assert_eq!(body["toolChoice"]["type"], "required");
}

#[test]
fn a_turn_that_needs_the_vision_tool_and_has_none_is_refused_rather_than_sent_blind() {
    for mode in [VisionMode::Optional, VisionMode::Required] {
        assert_eq!(
            agent_request_body(&seeing(mode), None),
            Err(AgentRequestError::VisionToolMissing)
        );
    }
    assert!(agent_request_body(&seeing(VisionMode::Unavailable), None).is_ok());
}

#[test]
fn the_one_model_that_reads_it_is_told_which_program_is_asking() {
    let body = parsed(&turn("zai/glm-5.2"), None);

    assert_eq!(body["headers"]["user-agent"], json!(USER_AGENT));
}

#[test]
fn every_other_model_is_sent_no_headers_at_all() {
    for model in ["poolside/laguna-s-2.1-free", "zai/glm-5.1", "zai/glm-5.2-fast"] {
        let body = parsed(&turn(model), None);

        assert_eq!(body.get("headers"), None, "{model}");
    }
}

#[test]
fn a_turn_carrying_resolved_images_must_say_what_shape_its_answer_takes() {
    let mut request = turn("anthropic/claude-opus-4.8");
    request.images = VerifiedImages::attached_to(0, vec![snapshot()]);

    assert_eq!(
        agent_request_body(&request, None),
        Err(AgentRequestError::MissingResponseFormat)
    );
}

#[test]
fn a_turn_asking_for_a_shaped_answer_without_images_is_refused() {
    let mut request = turn("anthropic/claude-opus-4.8");
    request.options.response_format = Some(StructuredResponseFormat {
        name: "vision".to_owned(),
        description: "what the image shows".to_owned(),
        schema: json!({ "type": "object" }),
    });

    assert_eq!(
        agent_request_body(&request, None),
        Err(AgentRequestError::ResponseFormatWithoutImages)
    );
}

#[test]
fn a_turn_overlays_selected_dynamic_schemas_beside_what_it_advertises() {
    let tools = agent_tools_json(
        &ToolSelection {
            advertised: Vec::new(),
            additional: Vec::new(),
            selected_dynamic: vec![trogonai_harness_contracts::provider::DynamicFunctionTool {
                name: ToolName::new("mcp_fs_read").expect("a name"),
                description: "Read".to_owned(),
                input_schema: json!({ "type": "object", "properties": {} }),
                mcp_binding: None,
            }],
        },
        VisionMode::Unavailable,
        None,
    )
    .expect("tools");

    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "mcp_fs_read");
}

#[test]
fn a_required_vision_turn_advertises_only_the_vision_tool() {
    let vision = spec("vision");
    let read_file = spec("read_file");
    let tools = agent_tools_json(
        &ToolSelection {
            advertised: vec![read_file.clone()],
            additional: vec![spec("read_file")],
            selected_dynamic: vec![trogonai_harness_contracts::provider::DynamicFunctionTool {
                name: ToolName::new("mcp_fs_read").expect("a name"),
                description: "Read".to_owned(),
                input_schema: json!({ "type": "object", "properties": {} }),
                mcp_binding: None,
            }],
        },
        VisionMode::Required,
        Some(&vision),
    )
    .expect("tools");

    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "vision");
    assert_eq!(tools[0]["description"].as_str(), Some("the vision tool"));
}

#[test]
fn the_worker_answering_about_an_image_advertises_what_it_was_handed() {
    let mut request = turn("anthropic/claude-opus-4.8");
    request.images = VerifiedImages::attached_to(0, vec![snapshot()]);
    request.options.vision = VisionMode::Required;
    request.options.response_format = Some(StructuredResponseFormat {
        name: "vision".to_owned(),
        description: "what the image shows".to_owned(),
        schema: json!({ "type": "object" }),
    });

    let body = parsed(&request, Some(&spec("vision")));

    assert_eq!(advertised(&body), ["read_file"]);
    assert_eq!(body["toolChoice"]["type"], "auto");
    assert_eq!(body["responseFormat"]["name"], "vision");
}
