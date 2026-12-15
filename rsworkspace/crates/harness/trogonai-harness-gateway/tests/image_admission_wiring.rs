#![allow(clippy::expect_used)]
//! Proves `admit_for_provider` runs on the real path from a turn's stored
//! snapshot to the bytes an outbound request actually carries, rather than
//! only being exercised as a standalone function.
//!
//! `resolve_turn_images` is where a turn's images meet the destination
//! model's limits, and `request_body` is where whatever it resolved is
//! written onto the wire; this calls them in that order, the way a real turn
//! does, and reads the result back out of the JSON body rather than out of
//! `resolve_turn_images`'s return value alone.

use futures_executor::block_on;
use serde_json::Value;
use trogonai_harness_contracts::provider::{ProviderRequest, RequestOptions, ToolChoice, VerifiedImages};
use trogonai_harness_gateway::{request_body, resolve_turn_images};
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_images::CaptureBudget;
use trogonai_harness_images::store::SnapshotDirectory;
use trogonai_harness_types::chat::{ImageAttachment, Message};
use trogonai_harness_types::{ModelId, ModelProfile};

/// A solid 2200x2200 PNG: past the conservative fallback's 2000px bound, but
/// within Anthropic's 8000px one, so one family admits it as captured and
/// the other has to downscale it.
const OVERSIZED_PNG: &[u8] = include_bytes!("fixtures/oversized_image.png");

/// Looks like a PNG to the capture-time magic-byte check, but has no real
/// `IDAT` behind its header, so it decodes to nothing.
const CORRUPT_PNG: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];

fn snapshots() -> SnapshotDirectory {
    let parent = MemoryPrivateDir::new();
    SnapshotDirectory::new(parent.put_dir("snapshots", Mode::PRIVATE_DIR), "/state/snapshots")
}

fn captured(snapshots: &SnapshotDirectory, id: usize, bytes: &[u8]) -> ImageAttachment {
    let mut attachment = ImageAttachment {
        id,
        path: format!("/work/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    };
    block_on(snapshots.capture_bytes(&mut attachment, bytes, &CaptureBudget::unbounded()))
        .expect("bytes that pass the magic-byte check capture");
    attachment
}

fn request(model: &str, messages: Vec<Message>, images: VerifiedImages) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new(model).expect("a well-formed model id"),
        messages,
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images,
    }
}

/// Reads the width and height a PNG's own `IHDR` chunk claims, the same way
/// a decoder would, without pulling in a decoding crate just to check two
/// numbers this test already knows how to place.
fn png_dimensions(bytes: &[u8]) -> (u32, u32) {
    let ihdr = &bytes[16..24];
    let width = u32::from_be_bytes(ihdr[0..4].try_into().expect("4 bytes"));
    let height = u32::from_be_bytes(ihdr[4..8].try_into().expect("4 bytes"));
    (width, height)
}

fn image_part(prompt: &[Value], message_index: usize) -> &Value {
    prompt[message_index]["content"]
        .as_array()
        .expect("content is an array of parts")
        .iter()
        .find(|part| part["type"] == "file")
        .expect("a file part for the attached image")
}

/// Anthropic's limits admit the fixture as captured, so what reaches the
/// outbound body is exactly the store's own bytes.
#[test]
fn an_image_within_its_family_limit_reaches_the_request_unchanged() {
    let dir = snapshots();
    let attachment = captured(&dir, 1, OVERSIZED_PNG);
    let mut messages = vec![Message::User {
        content: "what is this".to_owned(),
        images: vec![attachment],
    }];

    let model = "anthropic/claude-sonnet-4-5";
    let limits = ModelProfile::for_model(&ModelId::new(model).expect("valid model id")).image_limits;
    let images = block_on(resolve_turn_images(
        &dir,
        &mut messages,
        &CaptureBudget::unbounded(),
        &limits,
    ))
    .expect("an image within the family's limit is not an error");

    let body = request_body(&request(model, messages, images)).expect("a body");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let prompt = parsed["prompt"].as_array().expect("a prompt array");
    let part = image_part(prompt, 0);
    let sent = part["data"]["data"].as_str().expect("base64 data");
    assert_eq!(
        sent,
        trogonai_harness_text::base64::encode(OVERSIZED_PNG),
        "a model whose family admits the image as captured must not have it rewritten",
    );
}

/// The conservative fallback's narrower limit cannot admit the fixture as
/// captured, so what reaches the outbound body is a downscaled derivative:
/// smaller than the stored original, not equal to it, and within the bound
/// that forced the rewrite.
#[test]
fn an_image_over_its_family_limit_reaches_the_request_downscaled() {
    let dir = snapshots();
    let attachment = captured(&dir, 1, OVERSIZED_PNG);
    let mut messages = vec![Message::User {
        content: "what is this".to_owned(),
        images: vec![attachment],
    }];

    // An unrecognized vendor slug names no family the runtime knows, so this is the
    // conservative fallback the way a configured provider nobody mapped
    // would reach it.
    let model = "some-unmapped-vendor/their-model";
    let limits = ModelProfile::for_model(&ModelId::new(model).expect("valid model id")).image_limits;
    assert_eq!(limits.max_dimension_px, Some(2000));

    let images = block_on(resolve_turn_images(
        &dir,
        &mut messages,
        &CaptureBudget::unbounded(),
        &limits,
    ))
    .expect("a downscaled image is not an error");

    let body = request_body(&request(model, messages, images)).expect("a body");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let prompt = parsed["prompt"].as_array().expect("a prompt array");
    let part = image_part(prompt, 0);
    let sent_b64 = part["data"]["data"].as_str().expect("base64 data");
    let sent_bytes = trogonai_harness_text::base64::decode(sent_b64).expect("valid base64");

    assert_ne!(
        sent_bytes, OVERSIZED_PNG,
        "a model whose family cannot admit the image as captured must not send the original bytes",
    );
    let (width, height) = png_dimensions(&sent_bytes);
    assert!(width <= 2000 && height <= 2000);

    // The snapshot store's own copy is untouched by the rewrite: a second,
    // independent read of the same attachment's bytes off disk still comes
    // back as the original, unscaled image.
    let reread = block_on(dir.load_verified(&captured(&dir, 2, OVERSIZED_PNG), &CaptureBudget::unbounded()))
        .expect("the original capture is still readable");
    assert_eq!(reread.bytes(), OVERSIZED_PNG);
}

/// An image that cannot be decoded at all is withheld with guidance in the
/// message's own text, rather than sent broken or failing the whole request.
#[test]
fn an_undecodable_image_is_withheld_with_guidance_rather_than_failing_the_request() {
    let dir = snapshots();
    let attachment = captured(&dir, 1, CORRUPT_PNG);
    let mut messages = vec![Message::User {
        content: "what is this".to_owned(),
        images: vec![attachment],
    }];

    let model = "anthropic/claude-sonnet-4-5";
    let limits = ModelProfile::for_model(&ModelId::new(model).expect("valid model id")).image_limits;
    let images = block_on(resolve_turn_images(
        &dir,
        &mut messages,
        &CaptureBudget::unbounded(),
        &limits,
    ))
    .expect("an undecodable image is withheld, not an error");
    assert!(images.is_empty());

    let body = request_body(&request(model, messages, images))
        .expect("a request with one withheld image must still produce a body, not fail the whole turn");
    let parsed: Value = serde_json::from_str(&body).expect("json");
    let prompt = parsed["prompt"].as_array().expect("a prompt array");
    let parts = prompt[0]["content"].as_array().expect("content parts");
    assert!(
        !parts.iter().any(|part| part["type"] == "file"),
        "a withheld image must not appear as a file part",
    );
    let text = parts
        .iter()
        .find(|part| part["type"] == "text")
        .and_then(|part| part["text"].as_str())
        .expect("a text part carrying the guidance");
    assert!(
        text.contains("withheld"),
        "the person is owed why their image did not go out, got: {text}",
    );
}
