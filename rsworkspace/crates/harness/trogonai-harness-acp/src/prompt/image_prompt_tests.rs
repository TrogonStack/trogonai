//! A prompt's images, seen from the provider the ACP prompt handler sends to.
//!
//! These drive [`AcpPromptHandler`] the way the server does and read what the
//! provider was actually asked, so they prove admission is on the real prompt
//! path rather than only callable beside it.

use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::Context;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::stream;
use serde_json::json;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_images::{MediaAdmission, admit_for_provider};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{FinishReason, ModelProfile, ProviderCompletion, ProviderImageLimits};

use crate::fixture::{Collected, active_session, launch_config, server_host};
use crate::jsonrpc::RequestId;
use crate::prompt::handle_prompt::AcpPromptHandler;
use crate::prompt_seam::{PromptHandler, PromptHandles, PromptRequest, TerminalOutcome};
use crate::server::ServerState;
use crate::wire::StopReason;

/// Records every request it is sent and answers each with a plain stop.
#[derive(Default)]
struct RecordingModel {
    requests: Mutex<Vec<ProviderRequest>>,
}

impl RecordingModel {
    fn requests(&self) -> Vec<ProviderRequest> {
        self.requests.lock().expect("recorded requests not poisoned").clone()
    }
}

#[async_trait]
impl StreamProvider for RecordingModel {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests
            .lock()
            .expect("recorded requests not poisoned")
            .push(request);
        let completion = ProviderCompletion {
            content: Some("done".to_owned()),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }

    async fn models(&self) -> Result<Vec<trogonai_harness_types::ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

/// A session with no durable store, so its prompt images are snapshotted in
/// memory, whose model (`gpt-4`) names no vendor family and so is held to
/// the conservative fallback's 2000px bound, and which the gateway catalog
/// says reads images and files, so its prompts send image bytes.
fn setup(provider: Arc<RecordingModel>) -> PromptHandles<OfflineTransport> {
    let config = launch_config().with_stream_provider(provider);
    let mut state = ServerState::new(config, Box::new(Collected::default()), server_host());
    state.connection.borrow_mut().capability_resolver.adopt(
        vec![trogonai_harness_gateway::CatalogEntry {
            name: None,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            id: trogonai_harness_types::ModelId::new("gpt-4").expect("valid model id"),
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: false,
            reasoning_efforts: Vec::new(),
            supports_fast_mode: false,
            has_vision: true,
            has_file_input: true,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 0,
            max_tokens: 0,
            web_search_price: None,
        }],
        trogonai_harness_types::ProviderId::Gateway,
        trogonai_harness_auth::CatalogAccess::PublicOnly(
            trogonai_harness_auth::credentials::CatalogPublicOnly::NoCredential,
        ),
        state.host.clock.as_ref(),
    );
    let mut session = active_session();
    let root = trogonai_harness_session::root::SessionsRoot::over(
        trogonai_harness_host::private_state::PrivateStore::new(
            trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                trogonai_harness_host::Mode::PRIVATE_DIR,
            ),
        ),
        "/profile/sessions",
        trogonai_harness_session::log_markers::OpenMode::Writable,
    );
    let workspace_root = session.settings().workspace_root.clone();
    let writable = futures_executor::block_on(
        root.start_conversation_session(
            trogonai_harness_session::DurableSessionState::new(
                session.session_id.clone(),
                trogonai_harness_session::WorkspaceRoot::new(
                    workspace_root.as_path().to_str().expect("a utf-8 temp dir"),
                )
                .expect("a valid workspace root"),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences {
                    provider: None,
                    service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                    model: session.settings().model.clone(),
                    effort: trogonai_harness_types::ReasoningEffort::Auto,
                    fast_mode: false,
                },
            ),
            &state.host.log_options,
            &state.host.session_host(),
        ),
    )
    .expect("writable session log");
    session.log = crate::active_session::SessionLog::writable(
        trogonai_harness_session::NativeWritableSession::from_conversation(writable),
    );
    state.connection.borrow_mut().workspace_root = Some(workspace_root);
    state.active_session = Some(session);
    state.prompt_handles().expect("active session handles")
}

fn showing(handles: &PromptHandles<OfflineTransport>, png: &[u8]) -> PromptRequest {
    crate::prompt::test_support::read_input(
        handles,
        PromptRequest {
            input: Default::default(),
            id: Some(RequestId::Integer(7)),
            params: Some(json!({
                "sessionId": handles.session.session_id.as_str(),
                "prompt": [
                    {"type": "text", "text": "what is this"},
                    {"type": "image", "data": trogonai_harness_text::base64::encode(png), "mimeType": "image/png"},
                ]
            })),
            mode: handles.session.settings().mode.clone(),
            permission_mode: trogonai_harness_contracts::PermissionMode::Auto,
        },
    )
}

/// An image prompt that asks to carry on an interrupted turn the session never
/// saved, which the handler refuses before it runs anything.
fn continuing_nothing(handles: &PromptHandles<OfflineTransport>, png: &[u8]) -> PromptRequest {
    crate::prompt::test_support::read_input(
        handles,
        PromptRequest {
            input: Default::default(),
            id: Some(RequestId::Integer(9)),
            params: Some(json!({
                "sessionId": handles.session.session_id.as_str(),
                "_meta": {"trogonai": {"continueRecovery": true}},
                "prompt": [
                    {"type": "image", "data": trogonai_harness_text::base64::encode(png), "mimeType": "image/png"},
                ]
            })),
            mode: handles.session.settings().mode.clone(),
            permission_mode: trogonai_harness_contracts::PermissionMode::Auto,
        },
    )
}

fn asking(handles: &PromptHandles<OfflineTransport>, text: &str) -> PromptRequest {
    crate::prompt::test_support::read_input(
        handles,
        PromptRequest {
            input: Default::default(),
            id: Some(RequestId::Integer(8)),
            params: Some(json!({
                "sessionId": handles.session.session_id.as_str(),
                "prompt": [{"type": "text", "text": text}]
            })),
            mode: handles.session.settings().mode.clone(),
            permission_mode: trogonai_harness_contracts::PermissionMode::Auto,
        },
    )
}

/// The parts of every user entry in the body the gateway would be sent.
fn encoded_user_parts(request: &ProviderRequest) -> Vec<Vec<serde_json::Value>> {
    let body = trogonai_harness_gateway::request_body(request)
        .unwrap_or_else(|malformed| panic!("the gateway encoder refused the request: {malformed:?}"));
    let body: serde_json::Value = serde_json::from_str(&body).expect("json");
    body["prompt"]
        .as_array()
        .expect("a prompt")
        .iter()
        .filter(|entry| entry["role"] == "user")
        .map(|entry| entry["content"].as_array().expect("user parts").clone())
        .collect()
}

fn session_limits(handles: &PromptHandles<OfflineTransport>) -> ProviderImageLimits {
    ModelProfile::for_model(&handles.session.settings().model).image_limits
}

/// The width and height a PNG's own `IHDR` chunk claims.
fn png_dimensions(bytes: &[u8]) -> (u32, u32) {
    let width = u32::from_be_bytes(bytes[16..20].try_into().expect("4 bytes"));
    let height = u32::from_be_bytes(bytes[20..24].try_into().expect("4 bytes"));
    (width, height)
}

/// A solid black RGB PNG of `width` by `height`.
///
/// Written by hand so a test can ask for a canvas of any size without a
/// fixture file or an encoder dependency: every scanline is a zero filter
/// byte and zero pixels, which a fixed-Huffman deflate block spells as one
/// literal zero and then repeated 258-byte copies of the byte before, so even
/// a very large canvas compresses to a small file that still has to be fully
/// decoded to be resized.
fn solid_png(width: u32, height: u32) -> Vec<u8> {
    let row = 1 + 3 * u64::from(width);
    let raw_len = row * u64::from(height);

    let mut deflate = BitWriter::default();
    deflate.bits(1, 1);
    deflate.bits(1, 2);
    deflate.code(0x30, 8);
    let mut remaining = raw_len - 1;
    while remaining >= 258 {
        deflate.code(0xc5, 8);
        deflate.code(0, 5);
        remaining -= 258;
    }
    for _ in 0..remaining {
        deflate.code(0x30, 8);
    }
    deflate.code(0, 7);

    let mut idat = vec![0x78, 0x01];
    idat.extend(deflate.finish());
    let adler = (((raw_len % 65_521) as u32) << 16) | 1;
    idat.extend(adler.to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend(width.to_be_bytes());
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    for (kind, data) in [(b"IHDR", ihdr), (b"IDAT", idat), (b"IEND", Vec::new())] {
        png.extend(u32::try_from(data.len()).expect("chunk fits").to_be_bytes());
        let mut crc_input = kind.to_vec();
        crc_input.extend(&data);
        png.extend(kind);
        png.extend(&data);
        png.extend(crc32(&crc_input).to_be_bytes());
    }
    png
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    current: u8,
    filled: u8,
}

impl BitWriter {
    /// `count` bits of `value`, least significant first, as deflate writes
    /// header fields and extra bits.
    fn bits(&mut self, value: u32, count: u8) {
        for bit in 0..count {
            self.push(value >> bit & 1 == 1);
        }
    }

    /// A Huffman code of `count` bits, most significant first.
    fn code(&mut self, value: u32, count: u8) {
        for bit in (0..count).rev() {
            self.push(value >> bit & 1 == 1);
        }
    }

    fn push(&mut self, set: bool) {
        if set {
            self.current |= 1 << self.filled;
        }
        self.filled += 1;
        if self.filled == 8 {
            self.bytes.push(self.current);
            self.current = 0;
            self.filled = 0;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.filled > 0 {
            self.bytes.push(self.current);
        }
        self.bytes
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Looks like a PNG to the capture-time magic-byte check, but has nothing
/// behind its signature, so it decodes to nothing.
const CORRUPT_PNG: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3];

#[test]
fn the_hand_written_png_is_one_the_decoder_reads_at_its_stated_size() {
    let png = solid_png(37, 5);
    assert_eq!(png_dimensions(&png), (37, 5));
    assert_eq!(
        admit_for_provider(&png, "image/png", &ProviderImageLimits::conservative_fallback()),
        MediaAdmission::FitsAsIs,
        "a malformed fixture would be withheld here rather than admitted"
    );
}

#[test]
fn an_oversized_prompt_image_reaches_the_provider_downscaled() {
    let provider = Arc::new(RecordingModel::default());
    let handles = setup(Arc::clone(&provider));
    let original = solid_png(2200, 2200);
    assert_eq!(session_limits(&handles).max_dimension_px, Some(2000));

    let outcome =
        futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), showing(&handles, &original)))
            .expect("the prompt handler completes");

    assert!(
        matches!(
            outcome,
            TerminalOutcome::StopReason(StopReason::EndTurn)
                | TerminalOutcome::StopReasonWithUsage(StopReason::EndTurn, _)
        ),
        "an image that only needed shrinking must not fail the turn, got {outcome:?}"
    );
    let requests = provider.requests();
    let first = requests.first().expect("the provider was asked");
    let sent: Vec<_> = first
        .images
        .message_indexes()
        .flat_map(|index| first.images.for_message(index))
        .collect();
    assert_eq!(sent.len(), 1, "the one attached image is sent");
    assert_ne!(sent[0].bytes(), original.as_slice());
    let (width, height) = png_dimensions(sent[0].bytes());
    assert!(
        width <= 2000 && height <= 2000,
        "the provider must be sent the downscaled image, got {width}x{height}"
    );
}

#[test]
fn an_image_prompt_encodes_for_the_real_gateway_with_its_image_on_the_prompt() {
    let provider = Arc::new(RecordingModel::default());
    let handles = setup(Arc::clone(&provider));
    let original = solid_png(64, 64);

    let outcome =
        futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), showing(&handles, &original)))
            .expect("the prompt handler completes");

    assert!(
        matches!(
            outcome,
            TerminalOutcome::StopReason(StopReason::EndTurn)
                | TerminalOutcome::StopReasonWithUsage(StopReason::EndTurn, _)
        ),
        "got {outcome:?}"
    );
    let requests = provider.requests();
    let first = requests.first().expect("the provider was asked");
    let users = encoded_user_parts(first);
    let prompt = users.last().expect("the prompt is a user entry");
    assert!(
        prompt.iter().any(|part| part["type"] == "text"
            && part["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("what is this"))),
        "{prompt:?}"
    );
    let files: Vec<_> = prompt.iter().filter(|part| part["type"] == "file").collect();
    assert_eq!(files.len(), 1, "the image rides on the prompt: {prompt:?}");
    assert_eq!(files[0]["mediaType"], "image/png");
    assert_eq!(
        files[0]["data"]["data"].as_str(),
        Some(trogonai_harness_text::base64::encode(&original).as_str())
    );
}

#[test]
fn a_follow_up_prompt_still_shows_the_earlier_image_on_the_message_that_attached_it() {
    let provider = Arc::new(RecordingModel::default());
    let handles = setup(Arc::clone(&provider));
    let original = solid_png(64, 64);

    futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), showing(&handles, &original)))
        .expect("the first prompt completes");
    let outcome =
        futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), asking(&handles, "and now?")))
            .expect("the follow-up completes");

    assert!(
        matches!(
            outcome,
            TerminalOutcome::StopReason(StopReason::EndTurn)
                | TerminalOutcome::StopReasonWithUsage(StopReason::EndTurn, _)
        ),
        "got {outcome:?}"
    );
    let requests = provider.requests();
    let follow_up = requests.last().expect("the follow-up reached the provider");
    let users = encoded_user_parts(follow_up);
    let earlier = users
        .iter()
        .find(|parts| {
            parts.iter().any(|part| {
                part["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("what is this"))
            })
        })
        .expect("the earlier prompt is in the follow-up's history");
    assert_eq!(
        earlier.iter().filter(|part| part["type"] == "file").count(),
        1,
        "{earlier:?}"
    );
    let latest = users.last().expect("the follow-up prompt");
    assert!(latest.iter().all(|part| part["type"] != "file"), "{latest:?}");
}

#[test]
fn an_undecodable_prompt_image_is_withheld_with_guidance_and_the_turn_still_runs() {
    let provider = Arc::new(RecordingModel::default());
    let handles = setup(Arc::clone(&provider));

    let outcome =
        futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), showing(&handles, CORRUPT_PNG)))
            .expect("the prompt handler completes");

    assert!(
        matches!(
            outcome,
            TerminalOutcome::StopReason(StopReason::EndTurn)
                | TerminalOutcome::StopReasonWithUsage(StopReason::EndTurn, _)
        ),
        "one bad attachment must not fail the whole turn, got {outcome:?}"
    );
    let requests = provider.requests();
    let first = requests.first().expect("the provider was still asked");
    assert!(first.images.is_empty(), "nothing undecodable is sent");
    let told = first.messages.iter().any(|message| match message {
        Message::User { content, .. } => content.contains("what is this") && content.contains("[image withheld:"),
        _ => false,
    });
    assert!(
        told,
        "the prompt the provider sees must say why its image is missing: {:?}",
        first.messages
    );
}

#[test]
fn a_turn_refused_before_it_runs_leaves_no_image_snapshot_behind() {
    let provider = Arc::new(RecordingModel::default());
    let handles = setup(Arc::clone(&provider));
    let request = continuing_nothing(&handles, &solid_png(8, 8));
    let snapshots = &handles.session.component_image_snapshots;
    assert_eq!(
        snapshots.names().len(),
        1,
        "the prompt's image is snapshotted before the handler runs"
    );

    let outcome = futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), request))
        .expect("the prompt handler completes");

    assert!(
        matches!(&outcome, TerminalOutcome::RpcError(error) if error.message.contains("no saved turn to continue")),
        "there is no turn to continue, got {outcome:?}"
    );
    assert!(provider.requests().is_empty(), "the turn never ran");
    assert_eq!(
        snapshots.names(),
        Vec::<String>::new(),
        "a refusal before the turn runs lets its snapshots go"
    );
}

#[test]
fn a_cancel_during_a_slow_admission_stops_the_turn_without_waiting_for_it() {
    let provider = Arc::new(RecordingModel::default());
    let handles = setup(Arc::clone(&provider));
    let original = solid_png(6000, 6000);

    let started = Instant::now();
    let direct = admit_for_provider(&original, "image/png", &session_limits(&handles));
    let admission_takes = started.elapsed();
    assert!(
        matches!(direct, MediaAdmission::Downscaled(..)),
        "the fixture has to need real work for this test to mean anything"
    );

    let mut turn = pin!(AcpPromptHandler.handle_prompt(handles.clone(), showing(&handles, &original)));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    // Nothing before admission waits on wall-clock time in this in-memory
    // session, so a turn still pending after repeated polls is one parked on
    // the admission worker.
    for _ in 0..5 {
        assert!(turn.as_mut().poll(&mut context).is_pending());
        std::thread::sleep(Duration::from_millis(10));
    }

    let cancelled_at = Instant::now();
    handles.session.cancel_token.cancel();
    let outcome = futures_executor::block_on(turn).expect("the prompt handler completes");
    let stopped_after = cancelled_at.elapsed();

    assert_eq!(outcome, TerminalOutcome::StopReason(StopReason::Cancelled));
    assert!(
        provider.requests().is_empty(),
        "a turn cancelled before its images were ready never reaches the provider"
    );
    assert!(
        stopped_after * 4 < admission_takes,
        "cancellation took {stopped_after:?}; admission alone takes {admission_takes:?}, \
         so the turn must have stopped without waiting for it"
    );
}
