use std::sync::atomic::Ordering;

use super::*;
use crate::prompt_seam::{NoPromptHandler, PromptError, PromptHandles, PromptRequest};
use crate::session_backend::NoSessionBackend;
use crate::wire::StopReason;
use futures_executor::block_on;
use trogonai_harness_gateway::model_catalog::{CatalogFailure, CatalogSource, FailureCategory};
use trogonai_harness_host::memory::OfflineTransport;

pub(super) fn runtime() -> SessionRuntime<OfflineTransport> {
    runtime_with_handler(Rc::new(NoPromptHandler))
}

struct Tee {
    tap: crate::fixture::Collected,
    inner: ResponseSink,
}

impl FrameSink for Tee {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        let _ = self.tap.send(frame);
        self.inner.send(frame)
    }
}

pub(super) fn runtime_with_handler(
    handler: Rc<dyn PromptHandler<OfflineTransport>>,
) -> SessionRuntime<OfflineTransport> {
    runtime_with_tap(handler, crate::fixture::Collected::default())
}

pub(super) fn runtime_with_tap(
    handler: Rc<dyn PromptHandler<OfflineTransport>>,
    tap: crate::fixture::Collected,
) -> SessionRuntime<OfflineTransport> {
    let mut state = crate::fixture::server_state();
    Rc::get_mut(&mut state.cfg).unwrap().mode_registry =
        trogonai_harness_tooling::builtin_mode_set(trogonai_harness_tooling::ReadOnlyTools::none());
    state.connection.borrow_mut().initialized = true;
    let active = crate::fixture::active_session();
    crate::server::initial_session_mode(&state).unwrap().apply(&active);
    state.active_session = Some(active.clone());
    let responses = Responses::default();
    let permissions = Permissions::default();
    state.writer = SharedWriter::new(Box::new(Tee {
        tap,
        inner: ResponseSink {
            authority: None,
            responses: Arc::clone(&responses),
            permissions: Arc::clone(&permissions),
            outbound: Arc::clone(&state.outbound),
        },
    }));
    SessionRuntime::from_open_state(
        state,
        active,
        Rc::new(NoSessionBackend),
        handler,
        responses,
        permissions,
    )
}

fn effort(name: &str) -> ReasoningEffort {
    name.parse().expect("an effort name")
}

fn catalog_knows(runtime: &SessionRuntime<OfflineTransport>, efforts: &[&str], fast: bool) {
    let state = block_on(runtime.state.lock());
    let mut connection = state.connection.borrow_mut();
    connection.capability_resolver.adopt(
        vec![trogonai_harness_gateway::model_catalog::CatalogEntry {
            name: None,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            id: ModelId::new("gpt-4").expect("a model name"),
            model_type: "language".to_owned(),
            released: 0,
            has_tool_use: true,
            has_reasoning: true,
            reasoning_efforts: efforts.iter().map(|name| effort(name)).collect(),
            supports_fast_mode: fast,
            has_vision: false,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 0,
            max_tokens: 0,
            web_search_price: None,
        }],
        trogonai_harness_types::ProviderId::Gateway,
        trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
        state.host.clock.as_ref(),
    );
}

struct HostCatalog {
    answer: Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, FailureCategory>,
    reads: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl CatalogSource for HostCatalog {
    async fn fetch(
        &self,
        request: &CatalogRequest<'_>,
    ) -> Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, CatalogFailure> {
        assert_eq!(request.access, CatalogAccess::HostManaged);
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.answer.clone().map_err(CatalogFailure::new)
    }
}

fn host_catalog(
    answer: Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, FailureCategory>,
) -> Arc<HostCatalog> {
    Arc::new(HostCatalog {
        answer,
        reads: std::sync::atomic::AtomicUsize::new(0),
    })
}

fn offering(efforts: &[&str], fast: bool) -> trogonai_harness_gateway::model_catalog::CatalogEntry {
    trogonai_harness_gateway::model_catalog::CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: ModelId::new("gpt-4").expect("a model name"),
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: true,
        has_reasoning: true,
        reasoning_efforts: efforts.iter().map(|name| effort(name)).collect(),
        supports_fast_mode: fast,
        has_vision: false,
        has_file_input: false,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 0,
        max_tokens: 0,
        web_search_price: None,
    }
}

fn runtime_reading(catalog: Arc<HostCatalog>) -> SessionRuntime<OfflineTransport> {
    let runtime = runtime();
    {
        let mut state = block_on(runtime.state.lock());
        let cfg = Rc::get_mut(&mut state.cfg).expect("the only handle on the config");
        cfg.model_catalog = Some(catalog);
    }
    runtime
}

fn high_and_fast() -> ModelPreferences {
    ModelPreferences {
        effort: effort("high"),
        fast: FastModeChoice::On,
    }
}

#[test]
fn default_preferences_never_read_the_host_catalog() {
    let catalog = host_catalog(Ok(vec![offering(&["high"], true)]));
    let runtime = runtime_reading(catalog.clone());

    block_on(runtime.apply_preferences(&ModelPreferences::default())).expect("defaults are always admitted");

    assert_eq!(catalog.reads.load(Ordering::SeqCst), 0);
}

#[test]
fn the_host_catalog_is_read_once_and_vouches_for_effort_and_fast_mode() {
    let catalog = host_catalog(Ok(vec![offering(&["low", "high"], true)]));
    let runtime = runtime_reading(catalog.clone());

    block_on(runtime.apply_preferences(&high_and_fast())).expect("the host vouches for both");
    block_on(runtime.apply_preferences(&high_and_fast())).expect("still vouched for");

    assert_eq!(catalog.reads.load(Ordering::SeqCst), 1);
    let settings = runtime.active.settings().clone();
    assert_eq!(settings.effort, effort("high"));
    assert!(settings.fast_mode);
    let options = block_on(runtime.state.lock())
        .connection
        .borrow()
        .capability_resolver
        .available(&settings.model)
        .provider_options(&settings.effort, settings.fast_mode);
    assert_eq!(
        options
            .reasoning
            .as_ref()
            .map(trogonai_harness_types::EffortName::as_str),
        Some("high")
    );
    assert!(options.fast);
}

#[test]
fn a_host_catalog_outage_admits_only_what_the_model_intrinsically_offers() {
    let catalog = host_catalog(Err(FailureCategory::Transport));
    let runtime = runtime_reading(catalog.clone());

    let refused = block_on(runtime.apply_preferences(&high_and_fast()));

    assert_eq!(
        refused,
        Err(ModelPreferenceError::UnsupportedEffort {
            model: ModelId::new("gpt-4").expect("a model name"),
            effort: effort("high"),
        })
    );
    block_on(runtime.apply_preferences(&high_and_fast())).expect_err("still unconfirmed");
    assert_eq!(catalog.reads.load(Ordering::SeqCst), 1);
    let settings = runtime.active.settings();
    assert!(settings.effort.is_default());
    assert!(!settings.fast_mode);
}

#[test]
fn a_cancelled_host_catalog_read_refuses_without_remembering_a_verdict() {
    let catalog = host_catalog(Err(FailureCategory::Cancellation));
    let runtime = runtime_reading(catalog.clone());

    let refused = block_on(runtime.apply_preferences(&high_and_fast())).expect_err("nothing vouched for the model");

    assert_eq!(
        refused,
        ModelPreferenceError::Cancelled {
            model: ModelId::new("gpt-4").expect("a model name"),
        }
    );
    block_on(runtime.apply_preferences(&high_and_fast())).expect_err("still cancelled");
    assert_eq!(catalog.reads.load(Ordering::SeqCst), 2);
    let settings = runtime.active.settings();
    assert!(settings.effort.is_default());
    assert!(!settings.fast_mode);
}

#[test]
fn default_model_preferences_change_nothing_and_need_no_catalog() {
    let runtime = runtime();
    let before = runtime.active.settings().clone();

    block_on(runtime.apply_preferences(&ModelPreferences::default())).expect("defaults are always admitted");

    let after = runtime.active.settings();
    assert_eq!(after.effort, before.effort);
    assert_eq!(after.fast_mode, before.fast_mode);
}

#[test]
fn an_offered_effort_and_fast_mode_reach_the_provider_request() {
    let runtime = runtime();
    catalog_knows(&runtime, &["low", "high"], true);
    let preferences = ModelPreferences {
        effort: effort("high"),
        fast: FastModeChoice::On,
    };

    block_on(runtime.apply_preferences(&preferences)).expect("the model offers both");

    let settings = runtime.active.settings().clone();
    assert_eq!(settings.effort, effort("high"));
    assert!(settings.fast_mode);
    let capabilities = block_on(runtime.state.lock())
        .connection
        .borrow()
        .capability_resolver
        .available(&settings.model);
    let options = capabilities.provider_options(&settings.effort, settings.fast_mode);
    assert_eq!(
        options
            .reasoning
            .as_ref()
            .map(trogonai_harness_types::EffortName::as_str),
        Some("high")
    );
    assert!(options.fast);
}

#[test]
fn an_effort_the_model_does_not_offer_is_refused_naming_the_model() {
    let runtime = runtime();
    catalog_knows(&runtime, &["low"], false);
    let preferences = ModelPreferences {
        effort: effort("xhigh"),
        fast: FastModeChoice::Off,
    };

    let refused = block_on(runtime.apply_preferences(&preferences));

    assert_eq!(
        refused,
        Err(ModelPreferenceError::UnsupportedEffort {
            model: ModelId::new("gpt-4").expect("a model name"),
            effort: effort("xhigh"),
        })
    );
    assert!(runtime.active.settings().effort.is_default());
}

#[test]
fn fast_mode_the_model_cannot_serve_is_refused_naming_the_model() {
    let runtime = runtime();
    catalog_knows(&runtime, &["low"], false);
    let preferences = ModelPreferences {
        effort: ReasoningEffort::Auto,
        fast: FastModeChoice::On,
    };

    let refused = block_on(runtime.apply_preferences(&preferences)).expect_err("the model has no fast variant");

    assert_eq!(refused.to_string(), "fast mode is not available for model gpt-4");
    assert!(!runtime.active.settings().fast_mode);
}

#[test]
fn without_a_catalog_only_intrinsic_capabilities_are_admitted() {
    let named = ModelPreferences {
        effort: effort("high"),
        fast: FastModeChoice::Off,
    };
    let fast = ModelPreferences {
        effort: ReasoningEffort::Auto,
        fast: FastModeChoice::On,
    };
    let ordinary = ModelId::new("openai/gpt-5").expect("a model name");
    let intrinsically_fast = ModelId::new("xai/grok-code-fast").expect("a model name");

    assert!(
        named
            .admit(&ordinary, &Capabilities::for_model(ordinary.as_str()))
            .is_err()
    );
    assert!(
        fast.admit(&ordinary, &Capabilities::for_model(ordinary.as_str()))
            .is_err()
    );
    assert_eq!(
        fast.admit(
            &intrinsically_fast,
            &Capabilities::for_model(intrinsically_fast.as_str())
        ),
        Ok(())
    );
}

#[test]
fn typed_sessions_apply_the_named_default_permission_policy() {
    let runtime = runtime();
    let settings = runtime.active.settings();
    assert_eq!(settings.mode.as_str(), "ask");
    assert_eq!(
        settings.permission_mode,
        trogonai_harness_contracts::PermissionMode::Ask
    );
}

#[derive(Default)]
struct Events(RefCell<Vec<(TurnId, SessionEvent)>>);

impl SessionObserver for Events {
    fn observe(&self, _: &SessionId, turn: TurnId, event: SessionEvent) {
        self.0.borrow_mut().push((turn, event));
    }
}

#[test]
fn dropping_admission_while_the_state_is_locked_settles_its_receipt() {
    let runtime = runtime();
    let state = block_on(runtime.state.lock());
    let mut admission = Box::pin(runtime.prompt("one", "hello", &[]));
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(admission.as_mut().poll(&mut context).is_pending());
    assert!(runtime.busy.get());
    drop(admission);
    assert!(!runtime.busy.get());
    assert_eq!(runtime.result("one").disposition, Disposition::Unknown);
    assert!(runtime.active.cancel_flag.load(Ordering::SeqCst));
    drop(state);
    let (receipt, task) = block_on(runtime.prompt("one", "hello", &[]));
    assert_eq!(receipt.disposition, Disposition::Unknown);
    assert!(task.is_none());
}

#[test]
fn closing_while_admission_waits_cannot_start_a_turn_after_close() {
    let runtime = runtime();
    let state = block_on(runtime.state.lock());
    let mut admission = Box::pin(runtime.prompt("one", "hello", &[]));
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(admission.as_mut().poll(&mut context).is_pending());
    runtime.close();
    drop(state);
    let (receipt, task) = block_on(admission);
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(task.is_none());
    assert!(runtime.active.cancel_flag.load(Ordering::SeqCst));
    assert!(!runtime.busy.get());
}

#[test]
fn cancellation_during_admission_is_not_erased_by_prompt_initialization() {
    let runtime = runtime();
    let state = block_on(runtime.state.lock());
    let mut admission = Box::pin(runtime.prompt("one", "hello", &[]));
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(admission.as_mut().poll(&mut context).is_pending());
    assert_eq!(block_on(runtime.cancel("stop")).disposition, Disposition::Accepted);
    drop(state);
    let (receipt, task) = block_on(admission);
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(task.is_none());
    assert!(!runtime.closed.get());
    assert!(!runtime.busy.get());
}

#[test]
fn dropping_an_unpolled_turn_task_releases_admission_and_never_retries_it() {
    let runtime = runtime();
    let (receipt, task) = block_on(runtime.prompt("one", "hello", &[]));
    assert_eq!(receipt.disposition, Disposition::Pending);
    drop(task.unwrap());
    assert!(!runtime.busy.get());
    assert_eq!(runtime.result("one").disposition, Disposition::Unknown);
    let (receipt, task) = block_on(runtime.prompt("two", "next", &[]));
    assert_eq!(receipt.disposition, Disposition::Pending);
    assert!(!runtime.active.cancel_flag.load(Ordering::SeqCst));
    drop(task);
}

#[test]
fn close_releases_permission_waiters_even_while_the_state_lock_is_held() {
    let runtime = runtime();
    let outbound = Arc::clone(&runtime.cancellation.outbound);
    let id = outbound.begin_permission_request().unwrap();
    let _state = block_on(runtime.state.lock());
    runtime.close();
    assert_eq!(
        block_on(outbound.await_permission_decision(id)),
        trogonai_harness_permissions::PromptAnswer::Deny
    );
    assert!(runtime.active.cancel_flag.load(Ordering::SeqCst));
    let (receipt, task) = block_on(runtime.prompt("closed", "hello", &[]));
    assert_eq!(receipt.disposition, Disposition::Rejected);
    assert!(task.is_none());
}

#[derive(Default)]
struct RecordingPromptHandler {
    params: RefCell<Option<serde_json::Value>>,
}

#[async_trait::async_trait(?Send)]
impl PromptHandler<OfflineTransport> for RecordingPromptHandler {
    async fn handle_prompt(
        &self,
        _handles: PromptHandles<OfflineTransport>,
        request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        *self.params.borrow_mut() = request.params;
        Ok(TerminalOutcome::StopReason(StopReason::EndTurn))
    }
}

#[test]
fn a_pure_image_prompt_with_empty_text_carries_an_image_block() {
    let recorder = Rc::new(RecordingPromptHandler::default());
    let runtime = runtime_with_handler(recorder.clone());
    let image = PromptImage {
        bytes: b"not really a png".to_vec(),
        media_type: "image/png".to_owned(),
    };

    let (receipt, task) = block_on(runtime.prompt("one", "", std::slice::from_ref(&image)));
    assert_eq!(receipt.disposition, Disposition::Pending);
    block_on(task.expect("an admitted turn has a task"));

    assert_eq!(runtime.result("one").disposition, Disposition::Accepted);
    let params = recorder.params.borrow().clone().expect("recorded params");
    let blocks = params["prompt"].as_array().expect("a prompt array");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0], serde_json::json!({"type": "text", "text": ""}));
    assert_eq!(
        blocks[1],
        serde_json::json!({
            "type": "image",
            "data": trogonai_harness_text::base64::encode(&image.bytes),
            "mimeType": "image/png",
        })
    );
}

/// Proves the embed world's images reach the same capability gate a
/// native ACP client's image attachment already goes through, rather
/// than a separate, possibly-unguarded path.
///
/// The first half runs the real embed entry point
/// ([`SessionRuntime::prompt`]) and feeds what it dispatched through the
/// real [`crate::prompt::input::parse_prompt_input`], the same parser a
/// native `session/prompt` call is read by: the embed world names no
/// image-handling code of its own past the WIT boundary. The second half
/// takes the resulting image and runs it through the real
/// [`trogonai_harness_agent::vision::projection::project_request`], the one gate every
/// attempt's outbound request passes through, with a model that has no
/// native image support and no Vision fallback registered: nothing short
/// of a genuinely unavailable route is acceptable. The image must come
/// back out withheld, never reaching whatever would build the HTTP body.
#[test]
fn an_embedded_image_reaches_the_same_capability_gate_a_native_prompt_does() {
    let recorder = Rc::new(RecordingPromptHandler::default());
    let runtime = runtime_with_handler(recorder.clone());
    let image = PromptImage {
        bytes: b"not really a png".to_vec(),
        media_type: "image/png".to_owned(),
    };

    let (receipt, task) = block_on(runtime.prompt("one", "describe this", std::slice::from_ref(&image)));
    assert_eq!(receipt.disposition, Disposition::Pending);
    block_on(task.expect("an admitted turn has a task"));
    assert_eq!(runtime.result("one").disposition, Disposition::Accepted);

    let params = recorder.params.borrow().clone().expect("recorded params");
    let files = trogonai_harness_host::memory::MemoryFileSystem::new();
    let parsed = block_on(crate::prompt::input::parse_prompt_input(&files, Some(&params)))
        .expect("the dispatched params parse as an ordinary prompt");
    assert_eq!(parsed.pending_images.len(), 1);
    assert_eq!(parsed.pending_images[0].bytes, image.bytes);
    assert_eq!(parsed.pending_images[0].media_type, image.media_type);

    let catalog = vec![trogonai_harness_types::ImageAttachment {
        id: parsed.pending_images[0].id,
        path: format!("inline://image-{}", parsed.pending_images[0].id),
        media_type: parsed.pending_images[0].media_type.clone(),
        snapshot_path: None,
        snapshot_sha256: None,
    }];
    let messages = vec![trogonai_harness_types::Message::User {
        content: parsed.text.clone(),
        images: catalog.clone(),
    }];

    let projected = trogonai_harness_agent::vision::projection::project_request(
        trogonai_harness_agent::vision::projection::RequestProjectionInput {
            messages: &messages,
            current_user_message_index: 0,
            authorized_image_catalog: &catalog,
            prompt_has_attachments: true,
            images_pending: false,
            provider_image_support: trogonai_harness_gateway::capabilities::ImageInputSupport::NonNative,
            tool_result_text_limit: 64 * 1024,
            vision_tool_registered: false,
            forbids_tool_calls: false,
        },
    )
    .expect("the text-only view still builds for a model with no native image support");

    let trogonai_harness_types::Message::User { images, .. } = &projected.messages()[0] else {
        panic!("the projected request still opens with a user message");
    };
    assert!(
        images.is_empty(),
        "a model with no native image support must never be handed image bytes"
    );
}

#[test]
fn retrying_a_prompt_with_different_images_under_the_same_id_is_not_a_replay() {
    let runtime = runtime();
    let first = PromptImage {
        bytes: b"first".to_vec(),
        media_type: "image/png".to_owned(),
    };
    let second = PromptImage {
        bytes: b"second".to_vec(),
        media_type: "image/png".to_owned(),
    };

    let (first_receipt, _first_task) = block_on(runtime.prompt("one", "describe", std::slice::from_ref(&first)));
    assert_eq!(first_receipt.disposition, Disposition::Pending);

    let (second_receipt, second_task) = block_on(runtime.prompt("one", "describe", std::slice::from_ref(&second)));
    assert_eq!(second_receipt.disposition, Disposition::Rejected);
    assert_eq!(
        second_receipt.message.as_deref(),
        Some("request id already names different input")
    );
    assert!(second_task.is_none());
}

#[test]
fn steering_with_images_is_rejected_rather_than_silently_dropped() {
    let runtime = runtime();
    let image = SteerImageRef {
        sha256_hex: "ab".repeat(32),
        media_type: "image/png".to_owned(),
        byte_length: 4,
    };

    let result = runtime.steer("steer-one", "look again", std::slice::from_ref(&image));

    assert_eq!(result.disposition, Disposition::Rejected);
    assert_eq!(result.message.as_deref(), Some("steering carries no image channel"));
}

#[test]
fn early_handler_failures_emit_terminal_events_and_release_response_retention() {
    let runtime = runtime();
    let events = Rc::new(Events::default());
    block_on(runtime.observe(events.clone()));
    let (_, task) = block_on(runtime.prompt("one", "hello", &[]));
    block_on(task.unwrap());
    assert_eq!(runtime.result("one").disposition, Disposition::Rejected);
    assert!(!runtime.busy.get());
    assert!(runtime.responses.lock().unwrap().is_empty());
    let events = events.0.borrow();
    assert!(matches!(events[0].1, SessionEvent::Error { .. }));
    assert_eq!(
        events[1].1,
        SessionEvent::TurnFinished {
            outcome: TurnPresentationOutcome::Failed
        }
    );
    assert_eq!(events[0].0, events[1].0);
    assert_ne!(events[0].0.get(), 0);
}

#[test]
fn terminal_observation_follows_an_error_discovered_while_finalizing() {
    let runtime = runtime();
    let events = Rc::new(Events::default());
    block_on(runtime.observe(events.clone()));
    runtime.observed.observe(
        runtime.id(),
        TurnId::new(1),
        SessionEvent::TurnFinished {
            outcome: TurnPresentationOutcome::Completed,
        },
    );
    runtime
        .observed
        .finish(TurnPresentationOutcome::Failed, Some("durable commit failed"));
    let events = events.0.borrow();
    assert!(matches!(events[0].1, SessionEvent::Error { .. }));
    assert!(matches!(
        events[1].1,
        SessionEvent::TurnFinished {
            outcome: TurnPresentationOutcome::Failed
        }
    ));
}

#[test]
fn permission_answers_are_scoped_once_and_retries_replay_the_receipt() {
    let runtime = runtime();
    let outbound = &runtime.cancellation.outbound;
    let id = outbound.begin_permission_request().unwrap();
    block_on(runtime.state.lock())
        .writer
        .lock()
        .write_request(
            &RequestId::Integer(id.try_into().unwrap()),
            "session/request_permission",
            &serde_json::json!({}),
        )
        .unwrap();
    let permission = PermissionRequestId::new(id);
    let answer = runtime.respond_permission("answer", permission, PermissionOption::AllowOnce);
    assert_eq!(answer.disposition, Disposition::Accepted);
    assert_eq!(
        block_on(outbound.await_permission_decision(id)),
        trogonai_harness_permissions::PromptAnswer::Once
    );
    assert_eq!(
        runtime.respond_permission("answer", permission, PermissionOption::AllowOnce),
        answer
    );
    assert_eq!(
        runtime
            .respond_permission("second", permission, PermissionOption::AllowAlways)
            .disposition,
        Disposition::Rejected
    );
    assert_eq!(
        runtime
            .respond_permission(
                "unknown",
                PermissionRequestId::new(id + 1),
                PermissionOption::AllowAlways
            )
            .disposition,
        Disposition::Rejected
    );
}

#[test]
fn unsupported_client_requests_are_cancelled_instead_of_waiting_forever() {
    let runtime = runtime();
    let outbound = &runtime.cancellation.outbound;
    let kind = crate::outbound::OutboundKind::Elicitation;
    let id = outbound.begin(kind).unwrap();
    block_on(runtime.state.lock())
        .writer
        .lock()
        .write_request(
            &RequestId::Integer(id.try_into().unwrap()),
            "session/request_elicitation",
            &serde_json::json!({}),
        )
        .unwrap();
    assert!(block_on(outbound.await_response(id, kind)).unwrap().cancelled);
}

#[test]
fn retries_do_not_repeat_commands_and_changed_inputs_are_rejected() {
    let mut receipts = Receipts::default();
    receipts.admit("one", "prompt", "hello").unwrap();
    assert_eq!(
        receipts.admit("one", "prompt", "hello").unwrap_err().disposition,
        Disposition::Pending
    );
    receipts.finish("one", Disposition::Accepted, None);
    assert_eq!(
        receipts.admit("one", "prompt", "hello").unwrap_err().disposition,
        Disposition::Accepted
    );
    assert_eq!(
        receipts.admit("one", "prompt", "changed").unwrap_err().disposition,
        Disposition::Rejected
    );
    assert_eq!(
        receipts.admit("one", "cancel", "").unwrap_err().disposition,
        Disposition::Rejected
    );
}

#[test]
fn exhausted_command_retention_closes_work_instead_of_disabling_cancellation() {
    let runtime = runtime();
    for number in 0..MAX_COMMANDS {
        runtime
            .receipts
            .borrow_mut()
            .admit(&format!("command-{number}"), "steer", "text")
            .unwrap();
    }
    let id = runtime.cancellation.outbound.begin_permission_request().unwrap();
    assert_eq!(
        block_on(runtime.cancel("last-control")).disposition,
        Disposition::Rejected
    );
    assert!(runtime.closed.get());
    assert_eq!(
        block_on(runtime.cancellation.outbound.await_permission_decision(id)),
        trogonai_harness_permissions::PromptAnswer::Deny
    );
}

#[test]
fn opening_model_reports_the_active_route_until_close() {
    let runtime = runtime();
    assert_eq!(
        runtime.opening_model(),
        Some(("gpt-4".to_owned(), "gateway".to_owned()))
    );
    runtime.active.settings_mut().provider = trogonai_harness_types::ProviderId::parse("custom").unwrap();
    assert_eq!(runtime.opening_model(), Some(("gpt-4".to_owned(), "custom".to_owned())));
    runtime.close();
    assert!(runtime.opening_model().is_none());
}
