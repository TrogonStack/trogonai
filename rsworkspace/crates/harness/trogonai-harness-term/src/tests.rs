use std::future::Future;
use std::path::Path;

use futures_util::FutureExt;
use trogonai_harness_agent::contract_gate::ActiveContract;
use trogonai_harness_agent::model_call_hook::{CallMessages, ModelCallIndex};
use trogonai_harness_contracts::{
    AttentionRequiredInput, HandlerError, Hook, Invocation, PostTurnEndInput, Scope, SessionEndHandler,
    SessionEndInput, SessionStartHandler, SessionStartInput, TurnStartHandler, TurnStartInput,
};
use trogonai_harness_host::ScriptedContractChecker;
use trogonai_harness_types::contract::TaskContract;
use trogonai_harness_types::{Message, TurnPresentationOutcome};

use super::*;

#[test]
fn every_skills_command_reports_the_missing_host_service() {
    let services = Services;
    for input in [
        "",
        "show sample",
        "install ./sample",
        "create sample",
        "remove sample",
        "path",
        "help",
    ] {
        let command = services.parse(input);
        let request = SkillsRequest::new(Path::new("/managed/skills"), &[]);
        let result = services
            .execute(command, request)
            .now_or_never()
            .expect("the unsupported service answers immediately");

        assert_eq!(
            result.expect_err("the profile has no skill service").message,
            "skills are unavailable in this component profile"
        );
    }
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
fn terminal_host_read_evidence_and_usage_are_typed() {
    let read = tool_read_evidence(wit_tool::FileRead {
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
    assert_eq!(read.modified, Some(UnixMillis::new(7)));
    assert_eq!(read.content_hash, ContentHash::from_bytes([3; 32]));
    assert_eq!(usage.output_tokens, 5);
    assert_eq!(usage.web_search_requests, 2);
}

#[test]
fn retained_resource_fields_share_the_tool_result_budget() {
    let resource = ToolLinkedResource::new("file:///report", Some("text/plain".to_owned()), Some("x".repeat(128)))
        .expect("a linked resource");
    let (text, fragments) = retain_output_fragments(
        "file:///report".to_owned(),
        vec![ToolOutputFragment::LinkedResource(resource)],
        64,
    );

    assert!(fragments.is_empty());
    assert!(text.contains("structured content omitted"));
    assert!(text.len() <= 64);
}

#[derive(Debug)]
struct TestClock;

impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

#[derive(Debug)]
struct TestEntropy;

impl Entropy for TestEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

#[test]
fn a_short_wait_for_input_stays_a_wait() {
    assert_eq!(poll_timeout_ms(PollTimeout::Immediate), Some(0));
    assert_eq!(poll_timeout_ms(PollTimeout::Forever), None);
    assert_eq!(poll_timeout_ms(PollTimeout::Until(Duration::ZERO)), Some(0));
    assert_eq!(poll_timeout_ms(PollTimeout::Until(Duration::from_micros(500))), Some(1));
    assert_eq!(poll_timeout_ms(PollTimeout::Until(Duration::from_millis(16))), Some(16));
    assert_eq!(
        poll_timeout_ms(PollTimeout::Until(Duration::from_nanos(16_000_001))),
        Some(17)
    );
    assert_eq!(poll_timeout_ms(PollTimeout::Until(Duration::MAX)), Some(u32::MAX));
}

#[derive(Debug)]
struct RecordedCommit {
    id: String,
    value: Vec<u8>,
    expected_revision: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
struct FakeSessionStoreBindings {
    loaded: RefCell<BTreeMap<String, RawLoadedSession>>,
    metadata: RefCell<Vec<RawSessionMetadata>>,
    loads: RefCell<Vec<String>>,
    commits: RefCell<Vec<RecordedCommit>>,
    list_count: RefCell<usize>,
}

impl SessionStoreBindings for Rc<FakeSessionStoreBindings> {
    fn load(&self, id: &str) -> Result<Option<RawLoadedSession>, SessionError> {
        self.loads.borrow_mut().push(id.to_owned());
        Ok(self.loaded.borrow().get(id).cloned())
    }

    fn commit(&self, id: &str, value: Vec<u8>, expected_revision: Option<Vec<u8>>) -> Result<Vec<u8>, SessionError> {
        self.commits.borrow_mut().push(RecordedCommit {
            id: id.to_owned(),
            value,
            expected_revision,
        });
        Ok(vec![9, 8, 7])
    }

    fn list(&self) -> Result<Vec<RawSessionMetadata>, SessionError> {
        *self.list_count.borrow_mut() += 1;
        Ok(self.metadata.borrow().clone())
    }
}

fn durable_session(id: &str, updated_at: i64) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new(id).expect("valid session id"),
        WorkspaceRoot::new("/workspace").expect("absolute workspace root"),
        UnixMillis::new(1),
        trogonai_harness_session::DurableSessionPreferences::new(
            ModelId::new(trogonai_harness_gateway::DEFAULT_MODEL).expect("valid default model"),
        ),
    );
    state.updated_at = UnixMillis::new(updated_at);
    state
}

fn encoded(state: &DurableSessionState) -> Vec<u8> {
    let mut value = String::new();
    encode_state(&mut value, state).expect("valid durable state");
    value.into_bytes()
}

fn adapter_fixture(
    states: &[DurableSessionState],
) -> (
    Rc<FakeSessionStoreBindings>,
    Rc<WitHostSessionStore<Rc<FakeSessionStoreBindings>>>,
) {
    let bindings = Rc::new(FakeSessionStoreBindings::default());
    for state in states {
        bindings.loaded.borrow_mut().insert(
            state.id.as_str().to_owned(),
            RawLoadedSession {
                value: encoded(state),
                revision: vec![1, 2, 3],
            },
        );
        bindings.metadata.borrow_mut().push(RawSessionMetadata {
            id: state.id.as_str().to_owned(),
            updated_at_ms: state.updated_at.as_millis(),
        });
    }
    let adapter = Rc::new(WitHostSessionStore {
        bindings: bindings.clone(),
        images: RefCell::default(),
        restore_notices: RefCell::default(),
    });
    (bindings, adapter)
}

fn size(rows: u16, columns: u16) -> WindowSize {
    WindowSize::new(rows, columns).expect("test size is valid")
}

#[test]
fn wit_adapter_loads_commits_and_lists_codec_state() {
    let state = durable_session("stored", 42);
    let (bindings, adapter) = adapter_fixture(std::slice::from_ref(&state));

    let loaded = adapter.load(&state.id).expect("load succeeds").expect("session exists");
    assert_eq!(loaded.state, state);
    assert_eq!(loaded.revision, vec![1, 2, 3]);

    let revision = adapter.commit(&state, Some(&loaded.revision)).expect("commit succeeds");
    assert_eq!(revision, vec![9, 8, 7]);
    let commits = bindings.commits.borrow();
    assert_eq!(commits[0].id, "stored");
    assert_eq!(commits[0].expected_revision, Some(vec![1, 2, 3]));
    assert_eq!(
        decode_state(
            &decode_session_envelope(std::str::from_utf8(&commits[0].value).expect("UTF-8 state")).0,
            DecodeLimits::default(),
        )
        .expect("adapter encoded durable state"),
        state
    );

    assert_eq!(
        adapter.list().expect("list succeeds"),
        vec![HostSessionMetadata {
            id: state.id,
            updated_at: UnixMillis::new(42),
        }]
    );
}

#[test]
fn resume_requests_route_through_the_wit_adapter() {
    let older = durable_session("older", 10);
    let latest = durable_session("latest", 20);
    let (bindings, adapter) = adapter_fixture(&[older, latest.clone()]);
    let mut persistence = Persistence::default();
    persistence.install_host_store(adapter.clone());
    let mut runtime = RuntimeSessionState {
        persistence,
        session: SessionRuntime::new(100),
        usage: trogonai_harness_types::ProviderUsage::default(),
    };

    apply_resume_request_to_state(ResumeRequest::Pick, adapter.as_ref(), &mut runtime).expect("picker lists sessions");
    assert_eq!(*bindings.list_count.borrow(), 1);
    assert!(runtime.persistence.active_session_id().is_none());

    apply_resume_request_to_state(ResumeRequest::Last, adapter.as_ref(), &mut runtime).expect("latest session resumes");
    assert_eq!(runtime.persistence.active_session_id(), Some(&latest.id));
    assert_eq!(runtime.session.snapshot_history(), latest.history.turns());
    assert_eq!(*bindings.list_count.borrow(), 2);
    assert_eq!(bindings.loads.borrow().as_slice(), ["latest"]);

    apply_resume_request_to_state(ResumeRequest::Id("older"), adapter.as_ref(), &mut runtime)
        .expect("named session resumes");
    assert_eq!(
        runtime.persistence.active_session_id().map(SessionId::as_str),
        Some("older")
    );
}

#[test]
fn fresh_sessions_commit_without_an_expected_revision() {
    let (bindings, adapter) = adapter_fixture(&[]);
    let mut persistence = Persistence::default();
    persistence.install_host_store(adapter);
    let state = fresh_host_state(
        &TestClock,
        &TestEntropy,
        "/workspace",
        ModelId::new(trogonai_harness_gateway::DEFAULT_MODEL).expect("valid default model"),
    )
    .expect("fresh state");
    let id = state.id.clone();
    persistence.install_fresh_host_session(state);

    persistence.commit_host_session().expect("fresh session commits");

    assert_eq!(persistence.active_session_id(), Some(&id));
    let commits = bindings.commits.borrow();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].expected_revision, None);
}

fn startup(initial_size: Option<WindowSize>) -> Startup {
    Startup {
        initial_size,
        launch: LaunchDocument::default(),
    }
}

#[test]
fn lifecycle_requires_initialize_and_shutdown_before_reinitialize() {
    let mut lifecycle = Lifecycle::new();
    assert_eq!(lifecycle.begin_run(), Err(TerminalRunError::NotInitialized));
    lifecycle
        .initialize(startup(Some(size(24, 80))))
        .expect("first initialization");
    assert_eq!(
        lifecycle.initialize(startup(None)),
        Err(TerminalRunError::AlreadyInitialized)
    );
    assert_eq!(lifecycle.begin_run(), Ok(startup(Some(size(24, 80)))));
    lifecycle.finish_run();
    assert_eq!(lifecycle.begin_run(), Err(TerminalRunError::AlreadyInitialized));
    lifecycle.shutdown().expect("initialized lifecycle shuts down");
    lifecycle
        .initialize(startup(None))
        .expect("shutdown permits reinitialization");
}

#[test]
fn the_host_launch_document_reaches_run_intact() {
    let launch = LaunchDocument {
        launch: AppliedInteractiveLaunch {
            requested_resume: Some(LaunchResumeTarget::Last),
            record_requested: true,
            ..AppliedInteractiveLaunch::default()
        },
        model: Some(ModelId::new("provider/launch-model").expect("a model id")),
        permission_mode: Some(trogonai_harness_contracts::PermissionMode::Ask),
    };
    let mut lifecycle = Lifecycle::new();
    lifecycle
        .initialize(Startup {
            initial_size: None,
            launch: launch.clone(),
        })
        .expect("initialization");
    assert_eq!(
        lifecycle.begin_run().expect("run").launch,
        launch,
        "run must see the launch initialize accepted"
    );
}

#[test]
fn an_accepted_model_is_the_model_the_next_launch_starts_with() {
    let accepted = ModelId::new("openai/gpt-5").expect("valid model id");
    let stored = stored_model_bytes(&accepted);
    assert_eq!(restored_model(Some(stored)), accepted);
}

#[test]
fn a_launch_without_a_usable_stored_model_falls_back_to_the_default() {
    let default = ModelId::new(trogonai_harness_gateway::DEFAULT_MODEL).expect("default model");
    assert_eq!(restored_model(None), default);
    assert_eq!(restored_model(Some(vec![0xff, 0xfe])), default);
    assert_eq!(restored_model(Some(Vec::new())), default);
}

#[test]
fn a_model_named_at_launch_outranks_the_one_restored() {
    let named = ModelId::new("provider/launch-model").expect("valid model id");
    let accepted = ModelId::new("openai/gpt-5").expect("valid model id");
    let stored = Some(stored_model_bytes(&accepted));
    assert_eq!(initial_model(Some(named.clone()), stored.clone()), named);
    assert_eq!(initial_model(None, stored), accepted);
}

#[test]
fn a_permission_mode_named_at_launch_outranks_the_one_restored() {
    assert_eq!(
        initial_permission_mode(
            Some(trogonai_harness_contracts::PermissionMode::Yolo),
            Some(b"ask".to_vec())
        ),
        trogonai_harness_contracts::PermissionMode::Yolo
    );
    assert_eq!(
        initial_permission_mode(None, Some(b"ask".to_vec())),
        trogonai_harness_contracts::PermissionMode::Ask
    );
    assert_eq!(
        initial_permission_mode(None, Some(b"auto".to_vec())),
        trogonai_harness_contracts::PermissionMode::Auto
    );
    assert_eq!(
        initial_permission_mode(None, Some(b"full-access".to_vec())),
        trogonai_harness_contracts::PermissionMode::Yolo
    );
    assert_eq!(
        initial_permission_mode(None, Some(b"unexpected".to_vec())),
        trogonai_harness_contracts::PermissionMode::default()
    );
}

#[derive(Default)]
struct RecordedOutput {
    written: RefCell<Vec<u8>>,
}

impl RecordedOutput {
    fn rings(&self) -> usize {
        self.written.borrow().iter().filter(|byte| **byte == 0x07).count()
    }
}

impl TerminalOutput for RecordedOutput {
    fn write_frame(&self, bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
        self.written.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }
}

fn everything_on() -> Preferences {
    Preferences {
        turn_end: true,
        attention_required: true,
        max: true,
    }
}

fn interactive_turn(outcome: TurnPresentationOutcome) -> PostTurnEndInput {
    PostTurnEndInput {
        invocation: Invocation::new(Scope::interactive("/workspace")),
        outcome,
        provider_disposition: None,
    }
}

fn run_now<T>(future: impl Future<Output = T>) -> T {
    future
        .now_or_never()
        .expect("the notification hooks finish without waiting on anything")
}

#[test]
fn a_finished_turn_is_heard_once_the_screen_has_caught_up() {
    let output = RecordedOutput::default();
    let notifications = Notifications::new(&output, Arc::new(Tracer::disabled()));
    notifications.set_preferences(everything_on());
    let hooks = notifications.configure_lifecycle().expect("the hooks register once");
    assert!(hooks.has_post_turn_end());
    assert!(hooks.has_attention_required());

    run_now(hooks.run_post_turn_end(interactive_turn(TurnPresentationOutcome::Completed)));
    notifications.flush();
    assert_eq!(output.rings(), 0, "the answer is still being drawn");

    notifications.presentation_finished();
    notifications.flush();
    assert_eq!(output.rings(), 1);

    notifications.flush();
    assert_eq!(output.rings(), 1, "a sound already made is not owed again");
}

#[test]
fn a_question_is_heard_without_waiting_for_the_screen() {
    let output = RecordedOutput::default();
    let notifications = Notifications::new(&output, Arc::new(Tracer::disabled()));
    notifications.set_preferences(everything_on());
    let hooks = notifications.configure_lifecycle().expect("the hooks register once");

    run_now(hooks.run_attention_required(AttentionRequiredInput {
        invocation: Invocation::new(Scope::interactive("/workspace")),
        kind: AttentionKind::Permission,
    }));
    notifications.flush();
    assert_eq!(output.rings(), 1);
}

#[test]
fn a_turn_nobody_asked_to_hear_about_stays_quiet() {
    let output = RecordedOutput::default();
    let notifications = Notifications::new(&output, Arc::new(Tracer::disabled()));
    let hooks = notifications.configure_lifecycle().expect("the hooks register once");

    run_now(hooks.run_post_turn_end(interactive_turn(TurnPresentationOutcome::Failed)));
    notifications.presentation_finished();
    notifications.flush();
    notifications.play_cue(Cue::Bloom);
    notifications.play_max_cue(Cue::Toggle);
    assert_eq!(output.rings(), 0);

    notifications.set_preferences(Preferences {
        turn_end: true,
        attention_required: true,
        max: false,
    });
    run_now(hooks.run_post_turn_end(interactive_turn(TurnPresentationOutcome::Interrupted)));
    notifications.presentation_finished();
    notifications.flush();
    assert_eq!(output.rings(), 0, "a stopped turn already made its sound");
    notifications.play_cue(Cue::Press);
    assert_eq!(output.rings(), 1);
    notifications.play_max_cue(Cue::Toggle);
    assert_eq!(output.rings(), 1, "the loudest cues wait for the loudest setting");
}

#[test]
fn the_lifecycle_hooks_register_only_once() {
    let output = RecordedOutput::default();
    let notifications = Notifications::new(&output, Arc::new(Tracer::disabled()));
    notifications.configure_lifecycle().expect("the hooks register once");
    let again = notifications
        .configure_lifecycle()
        .err()
        .expect("a second registration is refused");
    assert_eq!(again.name.as_str(), TURN_END_HANDLER);
}

#[test]
fn a_host_refusal_keeps_its_category_for_the_turn() {
    let name = ToolName::new("lookup").expect("tool name");
    assert!(matches!(
        host_tool_refusal(&name, HostToolError::Cancelled),
        Err(ToolRunError::Cancelled)
    ));
    let denied = host_tool_refusal(&name, HostToolError::Denied).expect("a result");
    assert!(denied.denied);
    assert_eq!(denied.failure_kind, ToolFailureKind::Denied);
    assert!(denied.model_output.contains("lookup"));
    let invalid = host_tool_refusal(&name, HostToolError::InvalidRequest).expect("a result");
    assert!(!invalid.denied);
    assert_eq!(invalid.failure_kind, ToolFailureKind::Preflight);
    let deadline = host_tool_refusal(&name, HostToolError::Deadline).expect("a result");
    assert_eq!(deadline.failure_kind, ToolFailureKind::Apply);
    assert!(deadline.model_output.contains("deadline"));
    let unavailable = host_tool_refusal(&name, HostToolError::Unavailable).expect("a result");
    assert!(unavailable.model_output.contains("unavailable"));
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
fn a_missing_launch_document_is_a_plain_launch() {
    assert_eq!(parse_launch(None), Ok(LaunchDocument::default()));
}

#[test]
fn a_launch_document_selects_the_resumed_session() {
    let launch = parse_launch(Some(br#"{"resume":{"id":"session-7"}}"#)).expect("valid");
    assert_eq!(
        launch.launch.requested_resume,
        Some(LaunchResumeTarget::Id("session-7".to_owned()))
    );
}

#[test]
fn a_malformed_launch_document_is_invalid_configuration() {
    for bytes in [
        &b""[..],
        b"not json",
        br#"{"resumme":"last"}"#,
        br#"{"model":""}"#,
        br#"{"permissionMode":"code"}"#,
    ] {
        assert_eq!(
            parse_launch(Some(bytes)),
            Err(TerminalRunError::InvalidConfiguration),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn shutdown_before_initialize_is_rejected() {
    assert_eq!(Lifecycle::new().shutdown(), Err(TerminalRunError::NotInitialized));
}

#[test]
fn http_urls_preserve_authority_path_and_query() {
    let (_, authority, path) = split_url("https://example.test/v1/chat?stream=true").expect("valid URL");
    assert_eq!(authority, "example.test");
    assert_eq!(path, "/v1/chat?stream=true");
    assert!(split_url("file:///tmp/result").is_err());
}

#[test]
fn workspace_errors_keep_retry_relevant_categories() {
    assert!(matches!(
        map_workspace_error(WorkspaceError::Unavailable),
        WorkspaceExecuteError::Unavailable
    ));
    assert!(matches!(
        map_workspace_error(WorkspaceError::InvalidInput),
        WorkspaceExecuteError::InvalidInput
    ));
    assert!(matches!(
        map_workspace_error(WorkspaceError::Deadline),
        WorkspaceExecuteError::Deadline
    ));
    assert!(matches!(
        map_workspace_error(WorkspaceError::Denied),
        WorkspaceExecuteError::HostFailure
    ));
}

#[test]
fn a_requested_footer_frame_is_one_the_component_painter_owes() {
    let mut rendering = rendering::Rendering::default();
    assert!(
        !rendering
            .transcript
            .render_requests
            .has_reason(trogonai_harness_render::render_request::Reason::Footer)
    );
    rendering.request_footer();
    assert!(
        rendering
            .transcript
            .render_requests
            .has_reason(trogonai_harness_render::render_request::Reason::Footer)
    );
}

struct Veto;

#[async_trait(?Send)]
impl ModelCallHook for Veto {
    async fn before_call(&self, _: ModelCallIndex, _: &[Message]) -> CallMessages {
        CallMessages::Abort
    }
}

#[test]
fn a_tool_free_turn_cannot_stream_past_a_model_veto_or_an_active_contract() {
    let policies = TerminalPolicies::default();
    assert!(!policies.requires_agent());
    let veto = TerminalPolicies {
        model_call_hook: Some(Arc::new(Veto)),
        ..Default::default()
    };
    assert!(veto.requires_agent());

    let terms = TaskContract::from_json(
        r#"{"id":"proof","goal":"check","max_attempts":1,"checks":[{"id":"unit","run":["check"]}],"protect":["proof.txt"]}"#,
    )
    .expect("test contract");
    let active = ActiveContract::activate(terms, Arc::new(ScriptedContractChecker::new()))
        .now_or_never()
        .expect("scripted baseline")
        .expect("contract activates");
    policies.contract_slot.hold(Arc::new(active));
    assert!(policies.requires_agent());
}

struct Observer {
    name: HandlerName,
    events: Mutex<Vec<(Invocation, Option<bool>)>>,
}

impl Hook for Observer {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl SessionStartHandler for Observer {
    async fn run(&self, input: SessionStartInput) -> Result<(), HandlerError> {
        self.events
            .lock()
            .expect("events")
            .push((input.invocation, Some(input.resumable)));
        Ok(())
    }
}

#[async_trait]
impl SessionEndHandler for Observer {
    async fn run(&self, input: SessionEndInput) -> Result<(), HandlerError> {
        self.events.lock().expect("events").push((input.invocation, None));
        Ok(())
    }
}

#[async_trait]
impl TurnStartHandler for Observer {
    async fn run(&self, _: TurnStartInput) -> Result<(), HandlerError> {
        Ok(())
    }
}

#[test]
fn a_tool_free_turn_announces_only_session_changes_and_the_first_successful_save() {
    let observer = Arc::new(Observer {
        name: HandlerName::new("test").expect("name"),
        events: Mutex::default(),
    });
    let mut hooks = HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks.register_session_start(observer.clone()).expect("session start");
    hooks.register_session_end(observer.clone()).expect("session end");
    hooks.register_turn_start(observer.clone()).expect("turn start");
    let policies = TerminalPolicies {
        lifecycle_view: hooks.freeze(),
        ..Default::default()
    };
    assert!(policies.requires_agent());
    let first = SessionId::new("first").expect("id");
    let resumed = SessionId::new("resumed").expect("id");
    for live in [
        Some((first.clone(), false)),
        Some((first.clone(), true)),
        Some((first.clone(), true)),
        Some((resumed.clone(), true)),
        None,
        None,
    ] {
        policies
            .sync_session("/workspace", live)
            .now_or_never()
            .expect("synchronous observer");
    }
    let first = Invocation::new(Scope::interactive("/workspace").in_session(first));
    let resumed = Invocation::new(Scope::interactive("/workspace").in_session(resumed));
    assert_eq!(
        *observer.events.lock().expect("events"),
        [
            (first.clone(), Some(false)),
            (first.clone(), Some(true)),
            (first, None),
            (resumed.clone(), Some(true)),
            (resumed, None)
        ]
    );
}
