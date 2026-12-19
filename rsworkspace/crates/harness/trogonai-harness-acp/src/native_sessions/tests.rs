use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::attached_process::NoAttachedProcesses;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, OfflineTransport};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_images::snapshot::SnapshotUnavailableError;
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic;
use trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames;
use trogonai_harness_session::event_log::EventIdentifier;
use trogonai_harness_session::log::{Boundary, CrashPoints, InterruptedError, SessionOpenError};
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::reply_usage::ReplyUsage;
use trogonai_harness_session::resume::WritableResumeError;
use trogonai_harness_types::ImageAttachment;
use trogonai_harness_types::Profile;
use trogonai_harness_types::ProviderUsage;

use super::*;
use crate::embedding::FastModeChoice;
use crate::fixture::{self, Collected};
use crate::jsonrpc::RequestId;
use crate::prompt::tool_identity_record::ToolIdentity;
use crate::schema_conformance_tests::lost_paths;
use crate::server::ProfileHome;
use crate::sessions::SessionSpeedSelection;
use agent_client_protocol_schema::v1::{NewSessionResponse, SessionNotification};
use serde_json::json;
use std::future::Future;
use std::task::{Context, Poll};
use trogonai_harness_contracts::PermissionMode::{Ask, Auto, Yolo};
use trogonai_harness_session::durable_state::{RecoveryCheckpoint, RecoveryCheckpointDisposition};
use trogonai_harness_session::{DurableBytes, ProviderAttempts, RecoveryToolState, TurnAuthority};
use trogonai_harness_tooling::{Mode, Modes, ReadOnlyTools};
use trogonai_harness_types::lifecycle_id::{ToolLifecycleId, TurnId};
use trogonai_harness_types::{
    CommittedFileContent, CommittedFileKind, CommittedFileLine, CommittedFilePresentation, DiffStat, ExecutionMemory,
    ModelRecoveryAction, ModelRecoveryCause, PersistedToolResult, PersistedToolStatus, ProviderId, ToolCall,
    ToolCallId, ToolName, ToolResultMemory,
};

#[derive(Debug)]
struct Settings;

#[async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &SessionWorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("gpt-4").expect("valid model id"))
    }
}

struct NoImages;

#[async_trait(?Send)]
impl LegacyImageRepair for NoImages {
    async fn capture(
        &self,
        _images_dir: &Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }

    async fn discard(&self, _path: &str) {}
}

pub(crate) fn backend() -> NativeSessionBackend {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let http = Arc::new(OfflineTransport);
    let credentials = CredentialStore::new(
        PrivateStore::new(MemoryPrivateDir::new()),
        Arc::new(NoSecretStore),
        Arc::new(clock.clone()),
        Arc::new(timer.clone()),
    );
    let authorizer = Authorizer::new(
        http.clone(),
        Arc::new(clock.clone()),
        Arc::new(timer),
        Arc::new(FixedEntropy::zeroed()),
    );
    NativeSessionBackend::new(
        Arc::new(Settings),
        Box::new(NoImages),
        McpSeams {
            attach: Box::new(NoAttachedProcesses),
            http,
            session: Rc::new(McpSessionSeams {
                authorizer,
                credentials,
                credential_budget: Duration::from_secs(1),
                app_version: "test".to_owned(),
                limits: Limits::default(),
            }),
            reserved: Box::new(NoReservedToolNames),
            diagnostic: Box::new(BareProtocolDiagnostic),
        },
    )
}

pub(crate) fn home() -> ProfileHome {
    home_over(empty_home_dir())
}

fn empty_home_dir() -> Arc<MemoryPrivateDir> {
    let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    dir.put_dir(Profile::DIR_NAME, trogonai_harness_host::Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, trogonai_harness_host::Mode::PRIVATE_DIR);
    dir
}

fn home_over(dir: Arc<MemoryPrivateDir>) -> ProfileHome {
    ProfileHome {
        store: PrivateStore::new(dir),
        path: PathBuf::from("/home/ada"),
        actual_home: Some(PathBuf::from("/home/ada")),
    }
}

fn initialized_state(sink: Collected, home: Option<ProfileHome>) -> ServerState<OfflineTransport> {
    let mut host = fixture::server_host();
    host.home = home;
    let state = ServerState::new(fixture::launch_config(), Box::new(sink), host);
    {
        let mut connection = state.connection.borrow_mut();
        connection.initialized = true;
        connection.workspace_root = Some(WorkspaceRoot::new("/work/project").expect("valid workspace root"));
        connection.api_key = Some(Credential::new("rust-fixture-key").expect("valid credential"));
        connection.selected_model = Some(ModelId::new("gpt-4").expect("valid model id"));
        connection.configured_model = Some(ModelId::new("gpt-4").expect("valid model id"));
    }
    state
}

fn request(id: i64, method: &str, params: Value) -> Message {
    Message {
        id: Some(RequestId::Integer(id)),
        method: method.to_owned(),
        params: Some(params),
        result: None,
        error: None,
    }
}

fn frame(sink: &Collected, index: usize) -> Value {
    let frames = sink.frames();
    serde_json::from_str(&frames[index]).expect("a JSON frame")
}

fn response_with_id(sink: &Collected, id: i64) -> Value {
    sink.frames()
        .iter()
        .map(|frame| serde_json::from_str::<Value>(frame).expect("a JSON frame"))
        .find(|frame| frame.get("id").and_then(Value::as_i64) == Some(id))
        .expect("a response to the request")
}

#[test]
fn native_speed_persistence_failure_keeps_live_and_journal_preferences_coherent() {
    let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    dir.put_dir(Profile::DIR_NAME, trogonai_harness_host::Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, trogonai_harness_host::Mode::PRIVATE_DIR);
    let profile = ProfileHome {
        store: PrivateStore::new(dir.clone()),
        path: PathBuf::from("/home/ada"),
        actual_home: Some(PathBuf::from("/home/ada")),
    };
    let mut state = initialized_state(Collected::default(), Some(profile));
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({})))).unwrap();
    let active = state.active_session.as_ref().unwrap();
    let speed = SessionSpeedSelection::current(&active.settings()).with_fast(FastModeChoice::On);
    dir.faults().fail_file_sync_at(1);
    let failed = block_on(
        <NativeSessionBackend as SessionBackend<OfflineTransport>>::commit_speed(&backend, active, &state.host, speed),
    );
    assert!(failed.is_err());
    assert!(!active.settings().fast_mode);
    assert!(
        !block_on(active.log.lock())
            .as_ref()
            .unwrap()
            .state()
            .preferences
            .fast_mode
    );
    block_on(
        <NativeSessionBackend as SessionBackend<OfflineTransport>>::commit_speed(&backend, active, &state.host, speed),
    )
    .unwrap();
    let model = ModelId::new("plain").unwrap();
    let cleared = speed.supported(
        &trogonai_harness_gateway::capabilities::Capabilities::for_model(model.as_str()),
        trogonai_harness_types::ProviderId::Gateway,
    );
    dir.faults().fail_file_sync_at(1);
    let failed = block_on(
        <NativeSessionBackend as SessionBackend<OfflineTransport>>::commit_model(
            &backend,
            active,
            &state.host,
            &model,
            cleared,
        ),
    );
    assert!(failed.is_err());
    assert!(active.settings().fast_mode);
    assert_eq!(active.settings().model.as_str(), "gpt-4");
    let log = block_on(active.log.lock());
    let preferences = &log.as_ref().unwrap().state().preferences;
    assert!(preferences.fast_mode);
    assert_eq!(preferences.model.as_str(), "gpt-4");
}

#[test]
fn new_session_without_a_home_says_the_store_is_unavailable() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), None);
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    let reply = frame(&sink, 0);
    assert_eq!(reply["error"]["message"], "Session store not available");
    assert_eq!(reply["error"]["code"], error_code::INTERNAL_ERROR);
}

#[test]
fn upstream_carries_the_new_session_reply_and_its_commands_update_whole() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    block_on(backend().new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");

    let reply = response_with_id(&sink, 1);
    assert_eq!(
        lost_paths::<NewSessionResponse>(&reply["result"].to_string()),
        Ok(Vec::new())
    );
    let commands = frame(&sink, 1);
    assert_eq!(commands["method"], "session/update");
    assert_eq!(
        lost_paths::<SessionNotification>(&commands["params"].to_string()),
        Ok(Vec::new())
    );
}

#[test]
fn new_session_answers_with_its_id_and_the_commands_the_client_may_offer() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    let reply = response_with_id(&sink, 1);
    let session_id = reply["result"]["sessionId"].as_str().expect("a session id").to_owned();
    assert!(!session_id.is_empty());
    assert_eq!(reply["result"]["modes"]["currentModeId"], "inspect");
    assert_eq!(reply["result"]["configOptions"][0]["id"], "provider");
    assert_eq!(reply["result"]["configOptions"][1]["id"], "model");
    let commands = frame(&sink, 1);
    assert_eq!(commands["method"], "session/update");
    assert_eq!(
        commands["params"]["update"]["sessionUpdate"],
        "available_commands_update"
    );
    assert_eq!(
        state
            .active_session
            .as_ref()
            .map(|active| active.session_id.as_str().to_owned()),
        Some(session_id)
    );
    assert!(state.connection.borrow().subagent_store.is_some());
}

#[test]
fn new_loaded_and_resumed_sessions_honor_startup_permission() {
    for (configured, default, expected) in [
        (Some(Ask), "automatic", "confirm"),
        (Some(Ask), "unrestricted", "confirm"),
        (Some(Auto), "confirm", "automatic"),
        (Some(Yolo), "confirm", "unrestricted"),
        (Some(Ask), "confirm-later", "confirm-later"),
        (None, "automatic", "automatic"),
        (None, "confirm", "automatic"),
        (Some(Ask), "removed", "confirm"),
        (Some(Ask), "auto", "ask"),
        (Some(Auto), "auto", "auto"),
        (Some(Yolo), "auto", "full-access"),
        (None, "auto", "auto"),
    ] {
        for from_settings in [false, true] {
            let registry = Modes::new(
                ModeId::new(default).unwrap(),
                ReadOnlyTools::none(),
                [
                    Mode::new(ModeId::new("confirm").unwrap(), "Confirm").confirming(Ask),
                    Mode::new(ModeId::new("automatic").unwrap(), "Automatic").confirming(Auto),
                    Mode::new(ModeId::new("unrestricted").unwrap(), "Unrestricted").confirming(Yolo),
                    Mode::new(ModeId::new("confirm-later").unwrap(), "Confirm later").confirming(Ask),
                ],
            );
            let registry = if default == "auto" {
                trogonai_harness_tooling::builtin_mode_set(ReadOnlyTools::none())
            } else {
                registry
            };
            let sink = Collected::default();
            let backend = backend();
            let initialize = |home| {
                let mut host = fixture::server_host();
                host.home = Some(home);
                host.files = Arc::new(
                    trogonai_harness_host::memory::MemoryFileSystem::new()
                        .with_directory("/work/project")
                        .with_directory(std::env::current_dir().unwrap()),
                );
                let mut environment = trogonai_harness_host::MapEnvironment::new().with("HOME", "/home/ada");
                if !from_settings && let Some(permission) = configured {
                    environment = environment.with("TROGONAI_AGENT_PERMISSION_MODE", permission.label());
                }
                host.environment = Arc::new(environment);
                let mut cfg = fixture::launch_config().with_credential_override("rust-fixture-key");
                if !from_settings {
                    cfg = cfg
                        .with_home_override(PathBuf::from("/home/ada"))
                        .with_workspace_root_override(PathBuf::from("/work/project"));
                }
                cfg.mode_registry = registry.clone();
                let state = ServerState::new(cfg, Box::new(sink.clone()), host);
                block_on(crate::server::handle_initialize(
                    crate::wire::SessionMethods::ALL,
                    &state,
                    &request(80, "initialize", json!({"protocolVersion":1})),
                ))
                .unwrap();
                assert!(state.initialized(), "{:?}", sink.frames());
                state
            };
            let initial_home = if from_settings {
                let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
                let profile = dir.put_dir(Profile::DIR_NAME, trogonai_harness_host::Mode::PRIVATE_DIR);
                profile.put_dir(Profile::SESSIONS_DIR, trogonai_harness_host::Mode::PRIVATE_DIR);
                if let Some(permission) = configured {
                    profile.put_file(
                        "settings.json",
                        json!({"permission_mode": permission.label()}).to_string().into_bytes(),
                        trogonai_harness_host::Mode::PRIVATE_FILE,
                    );
                }
                ProfileHome {
                    store: PrivateStore::new(dir),
                    path: PathBuf::from("/home/ada"),
                    actual_home: Some(PathBuf::from("/home/ada")),
                }
            } else {
                home()
            };
            let mut state = initialize(initial_home);
            let permission = state.connection.borrow().permission_mode;
            let status = trogonai_harness_output::status::StatusSnapshot::new("model", permission, "/work/project")
                .with_modes(&registry)
                .unwrap();
            let status: serde_json::Value = serde_json::from_str(&status.render_json()).unwrap();
            assert_eq!(status["mode"], expected);
            assert!(state.active_session.is_none());
            block_on(backend.new_session(&mut state, &request(81, "session/new", json!({})))).unwrap();
            let session_id = response_with_id(&sink, 81)["result"]["sessionId"]
                .as_str()
                .unwrap()
                .to_owned();
            for id in [81, 82, 83, 84, 85] {
                if id > 83 {
                    let previous_home = state.host.home.as_ref().unwrap();
                    let host_home = ProfileHome {
                        store: previous_home.store.clone(),
                        path: previous_home.path.clone(),
                        actual_home: previous_home.actual_home.clone(),
                    };
                    block_on(state.release_active_session()).unwrap();
                    state = initialize(host_home);
                }
                if id != 81 {
                    let msg = request(
                        id,
                        if id % 2 == 0 { "session/load" } else { "session/resume" },
                        json!({"sessionId":session_id}),
                    );
                    if id % 2 == 0 {
                        block_on(backend.load_session(&mut state, &msg))
                    } else {
                        block_on(backend.resume_session(&mut state, &msg))
                    }
                    .unwrap();
                }
                let active = state.active_session.as_ref().unwrap();
                let settings = active.settings();
                assert_eq!(
                    settings.mode.as_str(),
                    expected,
                    "activation {id}, {configured:?}, {default}"
                );
                assert_eq!(settings.permission_mode, permission);
                assert_eq!(registry.lookup(&settings.mode).unwrap().permission_mode(), permission);
                let reply = response_with_id(&sink, id);
                assert_eq!(reply["result"]["modes"]["currentModeId"], status["mode"]);
                assert_eq!(reply["result"]["modes"]["availableModes"], status["modes"]);
                let config = reply["result"]["configOptions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| entry["id"] == "mode")
                    .unwrap();
                assert_eq!(config["currentValue"], expected);
                drop(settings);
                crate::server::apply_session_mode(
                    &registry,
                    active,
                    if default == "auto" {
                        "full-access"
                    } else {
                        "unrestricted"
                    },
                )
                .unwrap();
                assert_eq!(state.connection.borrow().permission_mode, permission);
            }
        }
    }
}

#[test]
fn an_unrepresented_startup_permission_rejects_activation_without_mutation() {
    for permission in [Ask, Auto, Yolo] {
        let sink = Collected::default();
        let backend = backend();
        let mut state = initialized_state(sink.clone(), Some(home()));
        block_on(backend.new_session(&mut state, &request(81, "session/new", json!({})))).unwrap();
        let active = state.active_session.as_ref().unwrap().clone();
        let before = active.settings().clone();
        let registry_permission = if permission == Ask { Yolo } else { Ask };
        Rc::get_mut(&mut state.cfg).unwrap().mode_registry = Modes::new(
            ModeId::new("only").unwrap(),
            ReadOnlyTools::none(),
            [
                Mode::new(ModeId::new("only").unwrap(), "Only").confirming(registry_permission),
                Mode::new(ModeId::new("only").unwrap(), "Shadowed").confirming(permission),
            ],
        );
        state.connection.borrow_mut().permission_mode = permission;
        for (id, method) in [
            (82, "session/new"),
            (83, "session/load"),
            (84, "session/resume"),
            (85, "_libtrogonai/new"),
        ] {
            let msg = request(id, method, json!({"sessionId":active.session_id.as_str()}));
            match method {
                "session/new" => block_on(backend.new_session(&mut state, &msg)),
                "session/load" => block_on(backend.load_session(&mut state, &msg)),
                "session/resume" => block_on(backend.resume_session(&mut state, &msg)),
                _ => block_on(backend.new_libtrogonai_session(&mut state, &msg)),
            }
            .unwrap();
            let reply = response_with_id(&sink, id);
            assert_eq!(reply["error"]["code"], error_code::INVALID_PARAMS, "{reply}");
            assert_eq!(state.active_session.as_ref().unwrap().session_id, active.session_id);
            assert_eq!(active.settings().mode, before.mode);
            assert_eq!(active.settings().permission_mode, before.permission_mode);
            assert!(active.log.is_writable());
            assert_eq!(state.connection.borrow().permission_mode, permission);
        }
    }
}

#[test]
fn a_session_just_created_is_left_out_of_the_list_until_something_is_said_and_still_loads_by_id() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();

    block_on(backend.list_sessions(&mut state, &request(2, "session/list", json!({}))))
        .expect("the answer reaches the client");
    assert_eq!(response_with_id(&sink, 2)["result"]["sessions"], json!([]));

    block_on(backend.load_session(
        &mut state,
        &request(3, "session/load", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");
    let loaded = response_with_id(&sink, 3);
    assert_eq!(loaded["result"]["modes"]["currentModeId"], "inspect");
    assert!(loaded["result"]["configOptions"].is_array());

    finish_turn(&state, "first");
    block_on(backend.list_sessions(&mut state, &request(4, "session/list", json!({}))))
        .expect("the answer reaches the client");
    let listed = response_with_id(&sink, 4);
    assert_eq!(listed["result"]["sessions"][0]["sessionId"], session_id);
    assert_eq!(listed["result"]["sessions"][0]["cwd"], "/work/project");
}

#[test]
fn a_clients_system_prompt_survives_a_new_session_and_a_later_load() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.new_session(
        &mut state,
        &request(
            1,
            "session/new",
            json!({
                "systemPrompt": [{"type": "text", "text": "Act like a pirate."}],
            }),
        ),
    ))
    .expect("the answer reaches the client");
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();
    assert_eq!(
        state
            .active_session
            .as_ref()
            .and_then(|active| active.client_system_prompt.borrow().clone())
            .as_ref()
            .map(ClientSystemPrompt::as_str),
        Some("Act like a pirate.")
    );

    block_on(backend.load_session(
        &mut state,
        &request(2, "session/load", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");
    assert_eq!(
        state
            .active_session
            .as_ref()
            .and_then(|active| active.client_system_prompt.borrow().clone())
            .as_ref()
            .map(ClientSystemPrompt::as_str),
        Some("Act like a pirate.")
    );
}

#[test]
fn a_malformed_client_system_prompt_is_rejected_before_a_session_exists() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({ "systemPrompt": [] }))))
        .expect("the answer reaches the client");
    let reply = response_with_id(&sink, 1);
    assert_eq!(
        reply["error"]["message"],
        "systemPrompt must contain at least one content block"
    );
    assert_eq!(reply["error"]["code"], error_code::INVALID_PARAMS);
    assert!(state.active_session.is_none());
}

#[test]
fn loading_a_session_nobody_started_is_not_found() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.load_session(
        &mut state,
        &request(1, "session/load", json!({ "sessionId": "session-nobody" })),
    ))
    .expect("the answer reaches the client");
    let reply = response_with_id(&sink, 1);
    assert_eq!(reply["error"]["message"], "Session not found");
    assert_eq!(reply["error"]["code"], error_code::INVALID_PARAMS);
}

#[test]
fn load_without_a_session_id_is_refused() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.load_session(&mut state, &request(1, "session/load", json!({}))))
        .expect("the answer reaches the client");
    assert_eq!(response_with_id(&sink, 1)["error"]["message"], "Missing sessionId");
}

#[test]
fn close_names_the_active_session_or_is_refused() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();

    block_on(backend.close_session(
        &mut state,
        &request(2, "session/close", json!({ "sessionId": "another" })),
    ))
    .expect("the answer reaches the client");
    assert_eq!(response_with_id(&sink, 2)["error"]["message"], "Session is not active");

    block_on(backend.close_session(
        &mut state,
        &request(3, "session/close", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");
    assert_eq!(response_with_id(&sink, 3)["result"], json!({}));
    assert!(state.active_session.is_none());
}

fn commit_on_active_log(state: &ServerState<OfflineTransport>, event: trogonai_harness_session::event_log::Event) {
    let active = state.active_session.as_ref().expect("an active session");
    let mut log = block_on(active.log.lock());
    let writable = log.as_mut().expect("a writable session log");
    block_on(writable.append_event(
        event,
        UnixMillis::new(200),
        trogonai_harness_session::log::FailedTailDisposition::RollbackBeforeAdapterContinue,
        &trogonai_harness_session::log::Options::default(),
        &state.host.session_host(),
    ))
    .expect("the event commits");
}

fn assistant_turn(prompt: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(trogonai_harness_types::history::AssistantHistoryTurn::new(
        trogonai_harness_types::UserTurn::new(prompt),
        "reply",
    )))
}

fn committed_turn(prompt: &str) -> trogonai_harness_session::event_log::Event {
    trogonai_harness_session::event_log::Event::HistoryTurnCommitted(
        trogonai_harness_session::event_log::HistoryTurnCommitted {
            conversation_language: trogonai_harness_types::ConversationLanguage::default(),
            total_input_tokens: 1,
            total_output_tokens: 1,
            work_id: None,
            turn: assistant_turn(prompt),
        },
    )
}

fn crashed_turn(prompt: &str) -> trogonai_harness_session::event_log::Event {
    trogonai_harness_session::event_log::Event::RecoveryCheckpointSet(Box::new(
        trogonai_harness_session::event_log::RecoveryCheckpointSet {
            checkpoint: RecoveryCheckpoint {
                disposition: RecoveryCheckpointDisposition::Continuable,
                turn_id: std::num::NonZeroU64::new(1).expect("nonzero"),
                user: trogonai_harness_types::UserTurn::new(prompt),
                assistant_source: DurableBytes::new(Vec::new()),
                execution: ExecutionMemory::default(),
                cause: ModelRecoveryCause::NetworkInterrupted,
                action: ModelRecoveryAction::Paused,
                tool_state: RecoveryToolState::None,
                authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("gpt-4").expect("a model name")),
                requested_fast_mode: false,
                fast_mode: false,
                attempts: ProviderAttempts::new(std::num::NonZeroUsize::new(3).expect("nonzero")),
            },
        },
    ))
}

fn last_session_title(sink: &Collected) -> Option<String> {
    sink.frames()
        .iter()
        .map(|frame| serde_json::from_str::<Value>(frame).expect("a JSON frame"))
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "session_info_update")
        .filter_map(|frame| frame["params"]["update"]["title"].as_str().map(str::to_owned))
        .next_back()
}

#[test]
fn a_session_whose_first_turn_crashed_is_titled_from_that_prompt_after_load() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();
    commit_on_active_log(&state, crashed_turn("The original durable prompt"));
    block_on(backend.close_session(
        &mut state,
        &request(2, "session/close", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");

    block_on(backend.load_session(
        &mut state,
        &request(3, "session/load", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");
    assert!(response_with_id(&sink, 3)["result"].is_object());
    let original = {
        let active = state.active_session.as_ref().expect("the session is active");
        let log = block_on(active.log.lock());
        log.as_ref()
            .expect("a writable session log")
            .state()
            .recovery_checkpoint
            .as_ref()
            .expect("the crashed turn is restored")
            .user
            .text
            .clone()
    };
    commit_on_active_log(&state, committed_turn(&original));
    commit_on_active_log(&state, committed_turn("A later prompt must not rename the session"));
    block_on(send_active_session_info_update(&state)).expect("the update reaches the client");

    assert_eq!(
        last_session_title(&sink).as_deref(),
        Some("The original durable prompt")
    );
}

/// Fails at `point` while armed, and watches otherwise.
struct StopWhileArmed {
    point: Boundary,
    armed: Arc<AtomicBool>,
    once: bool,
}

impl CrashPoints for StopWhileArmed {
    fn at(&self, point: Boundary) -> Result<(), InterruptedError> {
        if point != self.point || !self.armed.load(Ordering::SeqCst) {
            return Ok(());
        }
        if self.once {
            self.armed.store(false, Ordering::SeqCst);
        }
        Err(InterruptedError(point))
    }
}

/// How the store takes the write that carries a steer.
#[derive(Clone, Copy, Debug)]
enum SteerFault {
    /// Interrupted at this boundary, once or every time.
    Stop { point: Boundary, once: bool },
    /// The nth file sync fails.
    FileSync(u32),
    /// The nth directory sync fails.
    DirSync(u32),
    /// Every file sync fails.
    EveryFileSync,
}

/// Steers a session whose checkpoint is kept while `fault` is in place, ends
/// the process without closing it, and returns whether the steer was accepted
/// and the steers a fresh process loads.
fn steer_under(fault: SteerFault, loaded: bool) -> (bool, Vec<String>) {
    let dir = empty_home_dir();
    let armed = Arc::new(AtomicBool::new(false));
    let open = |sink: &Collected| {
        let mut state = initialized_state(sink.clone(), Some(home_over(dir.clone())));
        let host = Rc::get_mut(&mut state.host).expect("a unique host for this test");
        host.entropy = fixture::distinct_entropy();
        if let SteerFault::Stop { point, once } = fault {
            host.log_options.crash_points = Arc::new(StopWhileArmed {
                point,
                armed: Arc::clone(&armed),
                once,
            });
        }
        state
    };
    let load = |id: &str| {
        let sink = Collected::default();
        let mut state = open(&sink);
        block_on(backend().load_session(&mut state, &request(3, "session/load", json!({ "sessionId": id }))))
            .expect("the answer reaches the client");
        assert!(response_with_id(&sink, 3)["result"].is_object(), "{fault:?}");
        state
    };

    let sink = Collected::default();
    let mut state = open(&sink);
    block_on(backend().new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    let id = response_with_id(&sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();
    commit_on_active_log(&state, crashed_turn("hello"));
    if loaded {
        drop(state);
        state = load(&id);
    }

    match fault {
        SteerFault::Stop { .. } => armed.store(true, Ordering::SeqCst),
        SteerFault::FileSync(call) => dir.faults().fail_file_sync_at(call),
        SteerFault::DirSync(call) => dir.faults().fail_dir_sync_at(call),
        SteerFault::EveryFileSync => dir.faults().fail_file_sync(),
    }
    let active = state.active_session.as_ref().expect("an active session");
    let accepted = block_on(crate::prompt::recovery_checkpoint::keep_steer(
        active,
        &state.host,
        "use tabs",
    ))
    .is_ok();
    armed.store(false, Ordering::SeqCst);
    dir.faults().heal();
    drop(state);

    let state = load(&id);
    let active = state.active_session.as_ref().expect("an active session");
    let log = block_on(active.log.lock());
    let checkpoint = log
        .as_ref()
        .expect("a writable session log")
        .state()
        .recovery_checkpoint
        .as_ref()
        .expect("the turn is still saved");
    let steers = checkpoint
        .execution
        .steering
        .iter()
        .map(|steer| steer.text.clone())
        .collect();
    (accepted, steers)
}

#[test]
fn a_steer_is_saved_exactly_when_it_is_accepted() {
    let mut refused = [0, 0];
    for loaded in [false, true] {
        let stops = [
            Boundary::AfterEventAppend,
            Boundary::AfterEventSync,
            Boundary::AfterCommitIntentSync,
            Boundary::AfterWatermarkRename,
            Boundary::AfterTargetNamespaceSync,
            Boundary::AfterCommitIntentRemove,
        ]
        .into_iter()
        .flat_map(|point| [true, false].map(|once| SteerFault::Stop { point, once }));
        let syncs = (1..=12).flat_map(|call| [SteerFault::FileSync(call), SteerFault::DirSync(call)]);
        for fault in stops.chain(syncs).chain([SteerFault::EveryFileSync]) {
            let (accepted, steers) = steer_under(fault, loaded);
            let expected: &[&str] = if accepted { &["use tabs"] } else { &[] };
            assert_eq!(steers, expected, "{fault:?} loaded={loaded} accepted={accepted}");
            refused[usize::from(loaded)] += u32::from(!accepted);
        }
    }
    assert!(refused.iter().all(|count| *count > 0), "a fault was met: {refused:?}");
}

#[test]
fn a_refused_steer_leaves_the_turn_able_to_save() {
    let dir = empty_home_dir();
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home_over(dir.clone())));
    let host = Rc::get_mut(&mut state.host).expect("a unique host for this test");
    host.entropy = fixture::distinct_entropy();
    block_on(backend().new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    commit_on_active_log(&state, crashed_turn("hello"));
    dir.faults().fail_file_sync_at(1);

    let active = state.active_session.as_ref().expect("an active session");
    let refused = block_on(crate::prompt::recovery_checkpoint::keep_steer(
        active,
        &state.host,
        "use tabs",
    ));

    assert!(refused.is_err());
    commit_on_active_log(&state, crashed_turn("hello again"));
}

/// Builds a committed-file edit turn whose after-content is large enough
/// to spill once it is run through the real externalization path, the
/// way a live commit captures a presentation before it is persisted.
fn large_committed_file_turn(call_id: &str, byte: u8) -> HistoryTurn {
    let after = String::from_utf8(vec![byte; 32 * 1024]).expect("ascii bytes are valid utf-8");
    let presentation = CommittedFilePresentation {
        path: "src/large.rs".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![CommittedFileLine::addition(1, "changed")],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: Some(CommittedFileContent::inline("prior text")),
        after_content: Some(CommittedFileContent::inline(after)),
        review_lines: None,
        lifecycle_id: Some(ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new(call_id).expect("a call id"),
        )),
    };
    let mut result = PersistedToolResult::new(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        PersistedToolStatus::Success,
        "edited".to_owned(),
    );
    result.memory = ToolResultMemory::inline(6, 6, false).committing(presentation);
    let call = ToolCall::local(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        r#"{"path":"src/large.rs"}"#.to_owned(),
    );
    let mut turn = trogonai_harness_types::history::AssistantHistoryTurn::new(
        trogonai_harness_types::UserTurn::new("edit the large file"),
        "done",
    );
    turn.execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![call],
            vec![result],
        ));
    HistoryTurn::Assistant(Box::new(turn))
}

/// Runs a turn through the same externalization call a live commit makes
/// before persisting, so its committed file actually spills to the
/// active session's own artifact store rather than merely claiming to.
fn spill_turn_for_active_session(state: &ServerState<OfflineTransport>, turn: &mut HistoryTurn) {
    let active = state.active_session.as_ref().expect("an active session");
    let mut log = block_on(active.log.lock());
    let writable = log.as_mut().expect("a writable session log");
    let (handle, path) = {
        let path = writable
            .child_capability()
            .expect("a child capability")
            .display_session_path()
            .to_owned();
        (Arc::clone(writable.store().handle()), path)
    };
    let mut capability = block_on(trogonai_harness_session::child_store::SessionChildCapability::init(
        handle,
        path,
        trogonai_harness_session::child_store::Mode::Writable,
    ))
    .expect("a writable capability over the same session");
    block_on(
        trogonai_harness_session::execution_externalization::externalize_conversation_turn_results(
            turn,
            Some(&mut capability),
            false,
        ),
    )
    .expect("spilling a large committed-file snapshot does not fail");
}

fn committed_file_history_event(turn: HistoryTurn) -> trogonai_harness_session::event_log::Event {
    trogonai_harness_session::event_log::Event::HistoryTurnCommitted(
        trogonai_harness_session::event_log::HistoryTurnCommitted {
            conversation_language: trogonai_harness_types::ConversationLanguage::default(),
            total_input_tokens: 1,
            total_output_tokens: 1,
            work_id: None,
            turn,
        },
    )
}

/// A session whose history carries a spilled committed-file snapshot
/// still resumes cleanly over `session/resume`: the ACP surface never
/// touches committed-file content directly, so a spill must never be
/// able to turn into a resume failure there either.
#[test]
fn a_session_with_a_spilled_committed_file_resumes_without_failing_over_acp() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();

    let mut turn = large_committed_file_turn("acp-edit", b'a');
    spill_turn_for_active_session(&state, &mut turn);
    let HistoryTurn::Assistant(assistant) = &turn else {
        unreachable!("large_committed_file_turn always returns an assistant turn")
    };
    let spilled = assistant.execution.tool_steps[0].tool_results[0]
        .memory
        .committed_file()
        .expect("the committed file presentation survives externalization");
    assert!(
        spilled
            .after_content
            .as_ref()
            .and_then(trogonai_harness_types::CommittedFileContent::as_inline)
            .is_none(),
        "the after content must actually be spilled for this fixture to prove the surface never fails on it"
    );
    commit_on_active_log(&state, committed_file_history_event(turn));

    block_on(backend.close_session(
        &mut state,
        &request(2, "session/close", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");

    block_on(backend.resume_session(
        &mut state,
        &request(3, "session/resume", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");
    let resumed = response_with_id(&sink, 3);
    assert!(
        resumed.get("error").is_none(),
        "a spilled committed-file snapshot must never fail resume: {resumed}"
    );
    assert!(resumed["result"].is_object());
}

/// Builds an interrupted turn whose committed-file call finished before
/// the stop, with after-content large enough to spill once externalized,
/// the shape a turn takes when the model edits a file and the user then
/// cancels before the assistant finishes speaking.
fn large_committed_file_interrupted_turn(call_id: &str, byte: u8) -> HistoryTurn {
    let after = String::from_utf8(vec![byte; 32 * 1024]).expect("ascii bytes are valid utf-8");
    let presentation = CommittedFilePresentation {
        path: "src/large.rs".to_owned(),
        kind: CommittedFileKind::Edited,
        lines: vec![CommittedFileLine::addition(1, "changed")],
        stat: DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: Some(CommittedFileContent::inline("prior text")),
        after_content: Some(CommittedFileContent::inline(after)),
        review_lines: None,
        lifecycle_id: Some(ToolLifecycleId::new(
            TurnId::new(1),
            ToolCallId::new(call_id).expect("a call id"),
        )),
    };
    let mut result = PersistedToolResult::new(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        PersistedToolStatus::Success,
        "edited".to_owned(),
    );
    result.memory = ToolResultMemory::inline(6, 6, false).committing(presentation);
    let call = ToolCall::local(
        ToolCallId::new(call_id).expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        r#"{"path":"src/large.rs"}"#.to_owned(),
    );
    let mut turn = trogonai_harness_types::InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new(
        "edit the large file",
    ));
    turn.execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![call],
            vec![result],
        ));
    HistoryTurn::Interrupted(Box::new(turn))
}

/// An interrupted turn whose committed-file call already spilled still
/// resumes cleanly over `session/resume`: a turn the user cancelled
/// after a commit happened must not be able to turn that commit's spill
/// into a resume failure on the ACP surface either.
#[test]
fn a_session_with_a_spilled_committed_file_on_an_interrupted_turn_resumes_without_failing_over_acp() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend();
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the client");
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();

    let mut turn = large_committed_file_interrupted_turn("acp-interrupted-edit", b'z');
    spill_turn_for_active_session(&state, &mut turn);
    let HistoryTurn::Interrupted(interrupted) = &turn else {
        unreachable!("large_committed_file_interrupted_turn always returns an interrupted turn")
    };
    let spilled = interrupted.execution.tool_steps[0].tool_results[0]
        .memory
        .committed_file()
        .expect("the committed file presentation survives externalization");
    assert!(
        spilled
            .after_content
            .as_ref()
            .and_then(trogonai_harness_types::CommittedFileContent::as_inline)
            .is_none(),
        "the after content must actually be spilled for this fixture to prove the surface never fails on it"
    );
    commit_on_active_log(&state, committed_file_history_event(turn));

    block_on(backend.close_session(
        &mut state,
        &request(2, "session/close", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");

    block_on(backend.resume_session(
        &mut state,
        &request(3, "session/resume", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");
    let resumed = response_with_id(&sink, 3);
    assert!(
        resumed.get("error").is_none(),
        "a spilled committed-file snapshot on an interrupted turn must never fail resume: {resumed}"
    );
    assert!(resumed["result"].is_object());
}

#[test]
fn libtrogonai_fork_handle_restores_shared_history_into_another_connection() {
    let parent_sink = Collected::default();
    let mut parent = fixture::server_state_writing(parent_sink.clone());
    parent.active_session = Some(fixture::active_session());
    let parent_session = parent.active_session.as_ref().expect("parent session");
    parent_session
        .runtime
        .borrow_mut()
        .append_assistant_history_turn("question", "answer");
    let fork = request(
        10,
        "_libtrogonai/fork",
        json!({"sessionId": parent_session.session_id.as_str()}),
    );
    crate::server::handle_kernel_fork(&parent, &fork).expect("fork retained");
    let fork_handle = response_with_id(&parent_sink, 10)["result"]["forkHandle"]
        .as_str()
        .expect("fork handle")
        .to_owned();

    let child_sink = Collected::default();
    let mut child = initialized_state(child_sink.clone(), None);
    let backend = backend();
    block_on(backend.new_libtrogonai_session(
        &mut child,
        &request(11, "_libtrogonai/new", json!({"forkHandle": fork_handle})),
    ))
    .expect("child session created");

    let child_session = child.active_session.as_ref().expect("child session");
    assert_eq!(
        response_with_id(&child_sink, 11)["result"]["sessionId"],
        child_session.session_id.as_str()
    );
    assert_eq!(parent_session.runtime.borrow().history_len(), 1);
    assert_eq!(child_session.runtime.borrow().history_len(), 1);
    assert!(Arc::ptr_eq(
        &parent_session.runtime.borrow().shared_history(),
        &child_session.runtime.borrow().shared_history(),
    ));

    child_session
        .runtime
        .borrow_mut()
        .append_assistant_history_turn("follow-up", "child only");
    assert_eq!(parent_session.runtime.borrow().history_len(), 1);
    assert_eq!(child_session.runtime.borrow().history_len(), 2);
    assert!(!Arc::ptr_eq(
        &parent_session.runtime.borrow().shared_history(),
        &child_session.runtime.borrow().shared_history(),
    ));
}

#[test]
fn remove_is_not_a_native_method() {
    let sink = Collected::default();
    let mut state = initialized_state(sink, Some(home()));
    let backend = backend();
    let outcome = block_on(backend.remove_session(&mut state, &request(1, "x", json!({}))));
    assert!(matches!(outcome, Err(SessionBackendError::Unsupported)));
    assert_eq!(
        <NativeSessionBackend as SessionBackend<OfflineTransport>>::unsupported_message(&backend),
        "Method not found"
    );
}

const OTHER_SKILL: &str = "---\nname: other-skill\ndescription: Lives in the other workspace\n---\nBody.";

pub(crate) fn two_workspaces() -> trogonai_harness_host::memory::MemoryFileSystem {
    trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/work/project")
        .with_file("/work/other/.trogonai-agent/skills/other-skill/SKILL.md", OTHER_SKILL)
        .with_file("/work/plain.txt", "not a directory")
}

pub(crate) fn rebinding_state(
    sink: Collected,
    home: Option<ProfileHome>,
    files: Arc<dyn trogonai_harness_host::FileSystem>,
) -> ServerState<OfflineTransport> {
    let mut host = fixture::server_host();
    host.home = home;
    host.files = files;
    // Skill files are read through the platform's directory handles.
    host.platform = trogonai_harness_host::memory::memory_host(two_workspaces());
    host.entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::default());
    host.environment = Arc::new(trogonai_harness_host::MapEnvironment::new().with("HOME", "/home/ada"));
    let state = ServerState::new(fixture::launch_config(), Box::new(sink), host);
    {
        let mut connection = state.connection.borrow_mut();
        connection.initialized = true;
        connection.workspace_root = Some(WorkspaceRoot::new("/work/project").expect("valid workspace root"));
        connection.api_key = Some(Credential::new("rust-fixture-key").expect("valid credential"));
        connection.credential_source = Some(trogonai_harness_types::config::CredentialSource::AiGatewayApiKey);
        connection.account_id = Some("account-1".to_owned());
        connection.gateway_team = Some("team-1".to_owned());
        connection.selected_model = Some(ModelId::new("gpt-4").expect("valid model id"));
        connection.configured_model = Some(ModelId::new("gpt-4").expect("valid model id"));
    }
    state
}

fn workspace_state(state: &ServerState<OfflineTransport>) -> String {
    let connection = state.connection.borrow();
    format!(
        "{:?}|{:?}|{:?}|{:?}",
        connection.workspace_root, connection.workspace_access, connection.skills, connection.context_snapshot
    )
}

fn credential_state(state: &ServerState<OfflineTransport>) -> String {
    let connection = state.connection.borrow();
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        connection.api_key,
        connection.credential_source,
        connection.credential_refresh_after_ms,
        connection.account_id,
        connection.gateway_team,
        connection.resolved_credential,
        connection.provider
    )
}

fn active_id(state: &ServerState<OfflineTransport>) -> Option<String> {
    state
        .active_session
        .as_ref()
        .map(|active| active.session_id.as_str().to_owned())
}

fn connection_root(state: &ServerState<OfflineTransport>) -> Option<PathBuf> {
    state
        .connection
        .borrow()
        .workspace_root
        .as_ref()
        .map(|root| root.as_path().to_path_buf())
}

fn new_session_in(
    backend: &NativeSessionBackend,
    state: &mut ServerState<OfflineTransport>,
    sink: &Collected,
    id: i64,
    cwd: &str,
) -> String {
    new_session_with(backend, state, sink, id, json!({ "cwd": cwd }))
}

/// Starts a session with `params` and returns its id.
fn new_session_with(
    backend: &NativeSessionBackend,
    state: &mut ServerState<OfflineTransport>,
    sink: &Collected,
    id: i64,
    params: Value,
) -> String {
    block_on(backend.new_session(state, &request(id, "session/new", params))).expect("the answer reaches the client");
    response_with_id(sink, id)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned()
}

#[test]
fn a_client_cwd_rebinds_the_new_session_root_access_and_skills() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let backend = backend();
    assert!(state.connection.borrow().skills.directory().is_none());

    let session_id = new_session_in(&backend, &mut state, &sink, 1, "/work/other");

    assert_eq!(connection_root(&state), Some(PathBuf::from("/work/other")));
    let active = state.active_session.as_ref().expect("an active session");
    assert_eq!(active.session_id.as_str(), session_id);
    assert_eq!(active.settings().workspace_root.as_path(), Path::new("/work/other"));
    {
        let connection = state.connection.borrow();
        assert_eq!(
            connection.skills.directory(),
            Some(Path::new("/home/ada/.trogonai-agent/skills"))
        );
        let names: Vec<&str> = connection
            .skills
            .skills()
            .iter()
            .map(|skill| skill.name().as_str())
            .collect();
        assert_eq!(names, ["other-skill"]);
        assert_eq!(
            connection.context_snapshot,
            trogonai_harness_agent::context_contract::GatheredContextSnapshot::default()
        );
    }

    finish_turn(&state, "first");
    block_on(backend.list_sessions(&mut state, &request(2, "session/list", json!({}))))
        .expect("the answer reaches the client");
    let listed = response_with_id(&sink, 2);
    assert_eq!(listed["result"]["sessions"][0]["sessionId"], session_id);
    assert_eq!(listed["result"]["sessions"][0]["cwd"], "/work/other");
}

#[test]
fn a_cwd_naming_the_current_workspace_or_absent_does_not_rebind() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let backend = backend();
    let before = workspace_state(&state);

    new_session_in(&backend, &mut state, &sink, 1, "/work/project");
    assert_eq!(workspace_state(&state), before);

    block_on(backend.new_session(&mut state, &request(2, "session/new", json!({ "cwd": null }))))
        .expect("the answer reaches the client");
    assert!(response_with_id(&sink, 2)["result"].is_object());
    assert_eq!(workspace_state(&state), before);
}

#[test]
fn a_rejected_cwd_leaves_the_connection_workspace_and_active_session_untouched() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let backend = backend();
    let active = new_session_in(&backend, &mut state, &sink, 1, "/work/project");
    let before = workspace_state(&state);

    let cases = [
        (json!(7), "cwd must be a string"),
        (json!("work/other"), "cwd must be an absolute path"),
        (json!("/work/missing"), "cwd must name an existing directory"),
        (json!("/work/plain.txt"), "cwd must name an existing directory"),
    ];
    let mut id = 10;
    for (cwd, message) in cases {
        for method in ["session/new", "session/load", "session/resume"] {
            id += 1;
            let request = request(id, method, json!({ "sessionId": active, "cwd": cwd }));
            let outcome = match method {
                "session/new" => block_on(backend.new_session(&mut state, &request)),
                "session/load" => block_on(backend.load_session(&mut state, &request)),
                _ => block_on(backend.resume_session(&mut state, &request)),
            };
            outcome.expect("the answer reaches the client");
            let reply = response_with_id(&sink, id);
            assert_eq!(reply["error"]["message"], message, "{method} {cwd}");
            assert_eq!(reply["error"]["code"], error_code::INVALID_PARAMS);
            assert_eq!(workspace_state(&state), before, "{method} {cwd}");
            assert_eq!(active_id(&state).as_deref(), Some(active.as_str()));
        }
    }
}

#[test]
fn a_failure_after_staging_leaves_the_connection_workspace_untouched() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), None, Arc::new(two_workspaces()));
    let backend = backend();
    let before = workspace_state(&state);

    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({ "cwd": "/work/other" }))))
        .expect("the answer reaches the client");
    assert_eq!(
        response_with_id(&sink, 1)["error"]["message"],
        "Session store not available"
    );
    assert_eq!(workspace_state(&state), before);

    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let before = workspace_state(&state);
    for (id, method) in [(2, "session/load"), (3, "session/resume")] {
        let request = request(
            id,
            method,
            json!({ "sessionId": "session-nobody", "cwd": "/work/other" }),
        );
        let outcome = if method == "session/load" {
            block_on(backend.load_session(&mut state, &request))
        } else {
            block_on(backend.resume_session(&mut state, &request))
        };
        outcome.expect("the answer reaches the client");
        assert_eq!(response_with_id(&sink, id)["error"]["message"], "Session not found");
        assert_eq!(workspace_state(&state), before, "{method}");
    }
}

#[test]
fn load_and_resume_rebind_to_the_workspace_a_session_was_started_in() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let backend = backend();
    let other = new_session_in(&backend, &mut state, &sink, 1, "/work/other");

    for (id, method) in [(10, "session/load"), (20, "session/resume")] {
        new_session_in(&backend, &mut state, &sink, id, "/work/project");
        assert_eq!(connection_root(&state), Some(PathBuf::from("/work/project")));
        assert!(state.connection.borrow().skills.skills().is_empty());

        let request = request(id + 1, method, json!({ "sessionId": other, "cwd": "/work/other" }));
        let outcome = if method == "session/load" {
            block_on(backend.load_session(&mut state, &request))
        } else {
            block_on(backend.resume_session(&mut state, &request))
        };
        outcome.expect("the answer reaches the client");
        assert!(response_with_id(&sink, id + 1)["result"].is_object(), "{method}");
        assert_eq!(active_id(&state).as_deref(), Some(other.as_str()));
        assert_eq!(connection_root(&state), Some(PathBuf::from("/work/other")));
        assert_eq!(state.connection.borrow().skills.skills().len(), 1);
    }
}

#[test]
fn restoring_the_active_session_into_another_workspace_reopens_it_there() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let backend = backend();

    for (id, method, cwd) in [
        (2, "session/load", "/work/other"),
        (3, "session/resume", "/work/project"),
    ] {
        let active = new_session_in(&backend, &mut state, &sink, id * 10, "/work/project");
        let previous_store = state
            .active_session
            .as_ref()
            .and_then(|active| active.store.clone())
            .expect("a native session store");
        let request = request(id, method, json!({ "sessionId": active, "cwd": cwd }));
        if method == "session/load" {
            block_on(backend.load_session(&mut state, &request))
        } else {
            new_session_in(&backend, &mut state, &sink, id * 10 + 1, "/work/other");
            block_on(backend.resume_session(&mut state, &request))
        }
        .expect("the answer reaches the client");

        assert!(response_with_id(&sink, id)["result"].is_object(), "{method}");
        let reopened = state.active_session.as_ref().expect("the session is active");
        assert_eq!(reopened.session_id.as_str(), active);
        assert_ne!(
            reopened.store.as_ref().map(Rc::as_ptr),
            Some(Rc::as_ptr(&previous_store)),
            "{method}"
        );
        assert_eq!(reopened.settings().workspace_root.as_path(), Path::new(cwd));
        assert_eq!(connection_root(&state), Some(PathBuf::from(cwd)));
    }
}

#[test]
fn restoring_the_active_session_into_its_own_workspace_reattaches_it() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let backend = backend();
    let active = new_session_in(&backend, &mut state, &sink, 1, "/work/other");
    let previous = state.active_session.clone().expect("an active session");
    let before = workspace_state(&state);

    block_on(backend.load_session(
        &mut state,
        &request(2, "session/load", json!({ "sessionId": active, "cwd": "/work/other" })),
    ))
    .expect("the answer reaches the client");

    assert!(response_with_id(&sink, 2)["result"].is_object());
    let reattached = state.active_session.as_ref().expect("the session is active");
    assert_eq!(
        reattached.store.as_ref().map(Rc::as_ptr),
        previous.store.as_ref().map(Rc::as_ptr)
    );
    assert_eq!(workspace_state(&state), before);
}

/// A filesystem whose reads inside one directory never finish, so a
/// request staging that directory can be dropped part way through.
struct StallingInside {
    inner: trogonai_harness_host::memory::MemoryFileSystem,
    stalled: PathBuf,
}

impl StallingInside {
    async fn stall_on(&self, path: &Path) {
        if path.starts_with(&self.stalled) {
            std::future::pending::<()>().await;
        }
    }
}

#[async_trait]
impl trogonai_harness_host::FileSystem for StallingInside {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, trogonai_harness_host::FsError> {
        self.stall_on(path).await;
        self.inner.read(path).await
    }
    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), trogonai_harness_host::FsError> {
        self.inner.write(path, contents).await
    }
    async fn metadata(&self, path: &Path) -> Result<trogonai_harness_host::Metadata, trogonai_harness_host::FsError> {
        self.inner.metadata(path).await
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, trogonai_harness_host::FsError> {
        self.stall_on(path).await;
        self.inner.read_dir(path).await
    }
    async fn remove(&self, path: &Path) -> Result<(), trogonai_harness_host::FsError> {
        self.inner.remove(path).await
    }
    async fn remove_dir(&self, path: &Path) -> Result<(), trogonai_harness_host::FsError> {
        self.inner.remove_dir(path).await
    }
    async fn create_dir_all(&self, path: &Path) -> Result<(), trogonai_harness_host::FsError> {
        self.inner.create_dir_all(path).await
    }
    async fn rename(&self, from: &Path, to: &Path) -> Result<(), trogonai_harness_host::FsError> {
        self.inner.rename(from, to).await
    }
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, trogonai_harness_host::FsError> {
        self.inner.canonicalize(path).await
    }
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, trogonai_harness_host::FsError> {
        self.inner.read_link(path).await
    }
    async fn entry_identity(
        &self,
        path: &Path,
    ) -> Result<trogonai_harness_types::FileIdentity, trogonai_harness_host::FsError> {
        self.inner.entry_identity(path).await
    }
}

#[test]
fn a_rebind_dropped_mid_stage_leaves_the_connection_workspace_untouched() {
    let sink = Collected::default();
    let files = Arc::new(StallingInside {
        inner: two_workspaces(),
        stalled: PathBuf::from("/work/other"),
    });
    let mut state = rebinding_state(sink.clone(), Some(home()), files);
    let backend = backend();
    let active = new_session_in(&backend, &mut state, &sink, 1, "/work/project");
    let before = workspace_state(&state);
    let frames_before = sink.frames().len();

    let waker = futures_util::task::noop_waker();
    let mut context = Context::from_waker(&waker);
    for (id, method) in [(2, "session/new"), (3, "session/load"), (4, "session/resume")] {
        let request = request(id, method, json!({ "sessionId": active, "cwd": "/work/other" }));
        {
            let mut pending: std::pin::Pin<Box<dyn Future<Output = _>>> = match method {
                "session/new" => Box::pin(backend.new_session(&mut state, &request)),
                "session/load" => Box::pin(backend.load_session(&mut state, &request)),
                _ => Box::pin(backend.resume_session(&mut state, &request)),
            };
            assert!(matches!(pending.as_mut().poll(&mut context), Poll::Pending));
        }
        assert_eq!(workspace_state(&state), before, "{method}");
        assert_eq!(active_id(&state).as_deref(), Some(active.as_str()));
        assert_eq!(sink.frames().len(), frames_before);
    }
}

#[derive(Default)]
struct WatchedBroker {
    reached: std::sync::atomic::AtomicUsize,
}

impl WatchedBroker {
    fn reach(&self) {
        self.reached.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolCatalog for WatchedBroker {
    async fn search(
        &self,
        _query: &str,
        _limit: usize,
        _access: Access<'_>,
        _cancel: Option<&trogonai_harness_host::CancelToken>,
    ) -> Result<trogonai_harness_mcp::runtime::SearchResult, trogonai_harness_mcp::runtime::RuntimeError> {
        self.reach();
        Err(trogonai_harness_mcp::runtime::RuntimeError::failed("unreachable"))
    }

    async fn schema_for(
        &self,
        _name: &str,
        _access: Access<'_>,
        _cancel: Option<&trogonai_harness_host::CancelToken>,
    ) -> Result<Option<trogonai_harness_mcp::runtime::ToolSchemaResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        self.reach();
        Ok(None)
    }
}

#[async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolAdmission for WatchedBroker {
    async fn has(&self, _name: &str, _access: Access<'_>) -> bool {
        self.reach();
        false
    }

    async fn validate(
        &self,
        _name: &str,
        _arguments_json: &str,
        _access: Access<'_>,
    ) -> Result<trogonai_harness_mcp::runtime::ValidationResult, trogonai_harness_mcp::runtime::RuntimeError> {
        self.reach();
        Ok(trogonai_harness_mcp::runtime::ValidationResult::NotAvailable)
    }
}

#[async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolCaller for WatchedBroker {
    async fn call(
        &self,
        _name: &str,
        _arguments_json: &str,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        self.reach();
        Ok(None)
    }
}

#[async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolDirectory for WatchedBroker {
    async fn servers(
        &self,
        _access: Access<'_>,
    ) -> Result<Vec<trogonai_harness_mcp::runtime::DirectoryServer>, trogonai_harness_mcp::runtime::RuntimeError> {
        self.reach();
        Ok(Vec::new())
    }

    async fn search(
        &self,
        _search: trogonai_harness_mcp::runtime::DirectorySearch<'_>,
        _access: Access<'_>,
    ) -> Result<Vec<trogonai_harness_mcp::runtime::DirectoryTool>, trogonai_harness_mcp::runtime::RuntimeError> {
        self.reach();
        Ok(Vec::new())
    }

    async fn describe(
        &self,
        _name: &str,
        _access: Access<'_>,
    ) -> Result<Option<trogonai_harness_mcp::runtime::DirectoryTool>, trogonai_harness_mcp::runtime::RuntimeError> {
        self.reach();
        Ok(None)
    }
}

#[async_trait(?Send)]
impl crate::mcp_broker::AcpMcpBroker for WatchedBroker {
    async fn call_cancellable(
        &self,
        _name: &str,
        _arguments_json: &str,
        _meta: trogonai_harness_mcp::runtime::CallMeta<'_>,
        _cancel: &trogonai_harness_host::CancelToken,
        _progress: &mut dyn for<'a> FnMut(&'a str),
        _requests: Option<&dyn crate::mcp_broker::EngineRequestObserver>,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        self.reach();
        Ok(None)
    }
}

#[test]
fn a_workspace_rebind_leaves_credentials_and_the_component_broker_alone() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let broker = Arc::new(WatchedBroker::default());
    let installed: Arc<dyn crate::mcp_broker::AcpMcpBroker> = broker.clone();
    state.mcp_broker = Some(Arc::clone(&installed));
    let backend = backend();
    let credentials = credential_state(&state);
    let broker_holders = Arc::strong_count(&broker);

    let first = new_session_in(&backend, &mut state, &sink, 1, "/work/other");
    new_session_in(&backend, &mut state, &sink, 2, "/work/project");
    block_on(backend.resume_session(
        &mut state,
        &request(3, "session/resume", json!({ "sessionId": first, "cwd": "/work/other" })),
    ))
    .expect("the answer reaches the client");
    assert!(response_with_id(&sink, 3)["result"].is_object());
    assert_eq!(connection_root(&state), Some(PathBuf::from("/work/other")));

    assert_eq!(credential_state(&state), credentials);
    let active = state.active_session.as_ref().expect("an active session");
    assert_eq!(
        active.settings().api_key,
        Some(Credential::new("rust-fixture-key").expect("valid credential"))
    );
    assert!(Arc::ptr_eq(
        state.mcp_broker.as_ref().expect("the broker stays installed"),
        &installed
    ));
    assert_eq!(Arc::strong_count(&broker), broker_holders);
    assert_eq!(broker.reached.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(!state.host.cancel.is_cancelled());
}

#[test]
fn a_released_session_whose_log_owes_nothing_is_not_written_again() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let backend = backend();
    let session_id = new_session_in(&backend, &mut state, &sink, 1, "/work/project");
    let active = state.active_session.clone().expect("an active session");
    active
        .runtime
        .borrow_mut()
        .append_history_entry(HistoryTurn::CompactedSummary(
            trogonai_harness_types::history::CompactedSummaryHistoryTurn::new("only in memory", 1, 0),
        ));
    assert!(
        !block_on(active.log.lock())
            .as_ref()
            .expect("a writable session log")
            .needs_final_state_replacement()
    );

    block_on(state.release_active_session()).expect("the session releases");
    drop(active);

    assert!(state.active_session.is_none());
    let request = request(2, "session/load", json!({ "sessionId": session_id }));
    block_on(backend.load_session(&mut state, &request)).expect("the answer reaches the client");
    let loaded = state.active_session.as_ref().expect("the loaded session");
    assert!(loaded.runtime.borrow().history().is_empty());
}

#[test]
fn an_identity_noted_while_announcing_reaches_the_session_a_later_load_opens() {
    let sink = Collected::default();
    let mut state = rebinding_state(sink.clone(), Some(home()), Arc::new(two_workspaces()));
    let backend = backend();
    let session_id = new_session_in(&backend, &mut state, &sink, 1, "/work/project");
    let identity = ToolIdentity {
        server: "mini".to_owned(),
        tool: "browser_eval".to_owned(),
        title: Some("Evaluate JavaScript".to_owned()),
    };
    {
        let active = state.active_session.as_ref().expect("an active session");
        active
            .tool_identity_record
            .borrow_mut()
            .note("mcp__mini__browser_eval", identity.clone())
            .expect("room for a new name");
        let mut log = block_on(active.log.lock());
        let writable = log.as_mut().expect("a writable session log");
        block_on(active.persist_noted_tool_identities(writable));
    }
    block_on(state.release_active_session()).expect("the session releases");

    let request = request(2, "session/load", json!({ "sessionId": session_id }));
    block_on(backend.load_session(&mut state, &request)).expect("the answer reaches the client");

    assert!(response_with_id(&sink, 2)["result"].is_object());
    let active = state.active_session.as_ref().expect("the loaded session");
    assert_eq!(
        active.tool_identity_record.borrow().lookup("mcp__mini__browser_eval"),
        Some(&identity)
    );
}

#[path = "tests/hooks.rs"]
mod hooks_tests;
#[path = "tests/task_contract.rs"]
mod task_contract_tests;
#[path = "tests/v2_prompt_lifecycle.rs"]
mod v2_prompt_lifecycle_tests;

#[test]
fn typed_response_values_keep_the_bytes_of_the_json_macro() {
    let hooks = json!({"acknowledged": true, "extra": [1, 2.5, null]});
    let typed = serde_json::to_value(HooksMeta {
        trogonai: HooksMetaTrogonai { hooks: hooks.clone() },
    })
    .unwrap();
    assert_eq!(typed.to_string(), json!({"trogonai": {"hooks": hooks}}).to_string());
    assert_eq!(Value::Object(serde_json::Map::new()).to_string(), json!({}).to_string());
}

/// A journal store that cannot be reached.
struct UnreachableJournals;

#[async_trait]
impl JournalStore for UnreachableJournals {
    async fn load(
        &self,
        _id: &JournalId,
        _bounds: trogonai_harness_host::journal::LoadBounds,
    ) -> Result<trogonai_harness_host::journal::JournalLoad, trogonai_harness_host::journal::JournalStoreError> {
        Err(trogonai_harness_host::journal::JournalStoreError::Unavailable)
    }

    async fn append(
        &self,
        _id: &JournalId,
        _expected: trogonai_harness_host::journal::JournalCursor,
        _event: &[u8],
    ) -> Result<trogonai_harness_host::journal::JournalCursor, trogonai_harness_host::journal::JournalStoreError> {
        Err(trogonai_harness_host::journal::JournalStoreError::Unavailable)
    }

    async fn checkpoint(
        &self,
        _id: &JournalId,
        _expected: trogonai_harness_host::journal::JournalCursor,
        _snapshot: &[u8],
    ) -> Result<(), trogonai_harness_host::journal::JournalStoreError> {
        Err(trogonai_harness_host::journal::JournalStoreError::Unavailable)
    }
}

#[test]
fn a_new_session_keeps_its_journal_in_the_configured_store() {
    let mut state = initialized_state(Collected::default(), Some(home_over(empty_home_dir())));
    let store = Arc::new(trogonai_harness_host::memory::MemoryJournalStore::with_clock(
        state.host.clock.clone(),
    ));
    let backend = backend().with_journal(store);

    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({})))).unwrap();

    let active = state.active_session.as_ref().expect("the session started");
    assert!(active.journal.is_attached());
}

#[test]
fn a_session_whose_journal_cannot_open_is_not_started() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home_over(empty_home_dir())));
    let backend = backend().with_journal(Arc::new(UnreachableJournals));

    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({})))).unwrap();

    let reply = frame(&sink, 0);
    assert_eq!(reply["error"]["message"], "Failed to open the session journal");
    assert_eq!(reply["error"]["code"], error_code::INTERNAL_ERROR);
    assert!(state.active_session.is_none());
}

#[test]
fn a_journal_that_cannot_open_keeps_the_active_session_and_leaves_no_new_one() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home_over(empty_home_dir())));
    // Each session gets an id of its own.
    Rc::get_mut(&mut state.host)
        .expect("a unique host for this test")
        .entropy = fixture::distinct_entropy();
    block_on(backend().new_session(&mut state, &request(1, "session/new", json!({})))).unwrap();
    let kept = response_with_id(&sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();

    let journaled = backend().with_journal(Arc::new(UnreachableJournals));
    block_on(journaled.new_session(&mut state, &request(2, "session/new", json!({})))).unwrap();

    assert_eq!(
        response_with_id(&sink, 2)["error"]["message"],
        "Failed to open the session journal"
    );
    assert_eq!(
        state
            .active_session
            .as_ref()
            .map(|active| active.session_id.as_str().to_owned()),
        Some(kept.clone())
    );
    let workspace_root = state
        .connection
        .borrow()
        .workspace_root
        .clone()
        .expect("a bound workspace");
    let store = block_on(journaled.open_store(&state.host, &workspace_root, OpenMode::ReadOnly))
        .expect("the session store opens");
    let stored = block_on(listing::list_for_workspace(&store, &state.host.session_host()));
    let ids: Vec<&str> = stored.iter().map(|summary| summary.id.as_str()).collect();
    assert_eq!(ids, [kept.as_str()]);
}

#[test]
fn a_journal_already_written_to_is_not_taken_over_by_a_new_session() {
    // Sessions get the same id in states with the same fixture clock and entropy.
    let probe_sink = Collected::default();
    let mut probe = initialized_state(probe_sink.clone(), Some(home_over(empty_home_dir())));
    block_on(backend().new_session(&mut probe, &request(1, "session/new", json!({})))).unwrap();
    let id = response_with_id(&probe_sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home_over(empty_home_dir())));
    let store = Arc::new(trogonai_harness_host::memory::MemoryJournalStore::with_clock(
        state.host.clock.clone(),
    ));
    block_on(async {
        let mut journal = Journal::open(store.clone(), JournalId::new(&id).expect("a journal id"))
            .await
            .expect("the journal opens");
        journal
            .append(JournalEvent::ReplyUsage(ReplyUsage {
                id: EventIdentifier::from_bytes([9; 16]),
                usage: ProviderUsage::default(),
            }))
            .await
            .expect("the event is kept");
    });

    block_on(
        backend()
            .with_journal(store)
            .new_session(&mut state, &request(1, "session/new", json!({}))),
    )
    .unwrap();

    assert_eq!(
        response_with_id(&sink, 1)["error"]["message"],
        "Failed to open the session journal"
    );
    assert!(state.active_session.is_none());
}

#[test]
fn a_session_without_a_configured_journal_keeps_none() {
    let mut state = initialized_state(Collected::default(), Some(home_over(empty_home_dir())));

    block_on(backend().new_session(&mut state, &request(1, "session/new", json!({})))).unwrap();

    assert!(
        !state
            .active_session
            .as_ref()
            .expect("the session started")
            .journal
            .is_attached()
    );
}

/// One finished turn, written the way a prompt writes it: journal first,
/// then the local record.
fn finish_turn(state: &ServerState<OfflineTransport>, prompt: &str) {
    let active = state.active_session.as_ref().expect("an active session");
    let turn = assistant_turn(prompt);
    block_on(crate::prompt::history_turn::persist_acp_history_turn(
        active,
        turn,
        &state.host.log_options,
        &state.host,
        None,
    ))
    .expect("the turn is kept");
}

fn prompts(turns: &[HistoryTurn]) -> Vec<String> {
    turns
        .iter()
        .filter_map(|turn| turn.user().map(|user| user.text.clone()))
        .collect()
}

fn open_journal(
    store: &Arc<trogonai_harness_host::memory::MemoryJournalStore>,
    session_id: &str,
) -> trogonai_harness_agent::portable_journal::Journal {
    block_on(trogonai_harness_agent::portable_journal::Journal::open(
        store.clone(),
        JournalId::new(session_id).expect("a journal id"),
    ))
    .expect("the journal opens")
}

fn journaled_prompts(store: &Arc<trogonai_harness_host::memory::MemoryJournalStore>, session_id: &str) -> Vec<String> {
    prompts(open_journal(store, session_id).state().history())
}

/// Sends `session/load` for `session_id` and returns the reply.
fn load(
    backend: &NativeSessionBackend,
    state: &mut ServerState<OfflineTransport>,
    sink: &Collected,
    id: i64,
    session_id: &str,
) -> Value {
    block_on(backend.load_session(state, &request(id, "session/load", json!({ "sessionId": session_id }))))
        .expect("the answer reaches the client");
    response_with_id(sink, id)
}

fn active_prompts(state: &ServerState<OfflineTransport>) -> (Vec<String>, Vec<String>) {
    let active = state.active_session.as_ref().expect("an active session");
    let runtime = prompts(active.runtime.borrow().history());
    let log = block_on(active.log.lock());
    let local = prompts(log.as_ref().expect("a writable session log").state().history.turns());
    (runtime, local)
}

fn journal_store(state: &ServerState<OfflineTransport>) -> Arc<trogonai_harness_host::memory::MemoryJournalStore> {
    Arc::new(trogonai_harness_host::memory::MemoryJournalStore::with_clock(
        state.host.clock.clone(),
    ))
}

#[test]
fn a_loaded_session_keeps_journaling_its_turns() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let store = journal_store(&state);
    let backend = backend().with_journal(store.clone());
    let session_id = new_session_with(&backend, &mut state, &sink, 1, json!({}));
    finish_turn(&state, "first");
    block_on(state.release_active_session()).expect("the session releases");

    let reply_2 = load(&backend, &mut state, &sink, 2, &session_id);
    assert!(reply_2["result"].is_object());
    assert!(
        state
            .active_session
            .as_ref()
            .expect("the loaded session")
            .journal
            .is_attached()
    );
    finish_turn(&state, "second");

    assert_eq!(journaled_prompts(&store, &session_id), ["first", "second"]);
}

#[test]
fn a_resumed_session_keeps_journaling_its_turns() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let store = journal_store(&state);
    let backend = backend().with_journal(store.clone());
    let session_id = new_session_with(&backend, &mut state, &sink, 1, json!({}));
    finish_turn(&state, "first");
    block_on(state.release_active_session()).expect("the session releases");

    block_on(backend.resume_session(
        &mut state,
        &request(2, "session/resume", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the client");
    assert!(response_with_id(&sink, 2)["result"].is_object());
    finish_turn(&state, "second");

    assert_eq!(journaled_prompts(&store, &session_id), ["first", "second"]);
}

#[test]
fn a_turn_only_the_journal_kept_is_written_back_when_the_session_loads() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let store = journal_store(&state);
    let backend = backend().with_journal(store.clone());
    let session_id = new_session_with(&backend, &mut state, &sink, 1, json!({}));
    finish_turn(&state, "first");
    block_on(state.release_active_session()).expect("the session releases");
    // The agent stopped after the journal kept this turn and before the
    // local record did.
    {
        let mut journal = open_journal(&store, &session_id);
        block_on(
            journal.append(trogonai_harness_agent::portable_journal::JournalEvent::TurnCommitted(
                assistant_turn("second"),
            )),
        )
        .expect("the turn is journaled");
    }

    let reply_2 = load(&backend, &mut state, &sink, 2, &session_id);

    assert!(reply_2["result"].is_object());
    let (runtime, local) = active_prompts(&state);
    assert_eq!(runtime, ["first", "second"]);
    assert_eq!(local, ["first", "second"]);
    // The next load finds the two records agreeing.
    block_on(state.release_active_session()).expect("the session releases");
    let reply_3 = load(&backend, &mut state, &sink, 3, &session_id);
    assert!(reply_3["result"].is_object());
}

#[test]
fn a_session_whose_local_record_disagrees_with_its_journal_is_not_loaded() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let store = journal_store(&state);
    let backend = backend().with_journal(store.clone());
    let session_id = new_session_with(&backend, &mut state, &sink, 1, json!({}));
    finish_turn(&state, "first");
    commit_on_active_log(&state, committed_turn("only in the local record"));
    block_on(state.release_active_session()).expect("the session releases");

    let reply_2 = load(&backend, &mut state, &sink, 2, &session_id);

    let reply = reply_2;
    assert_eq!(
        reply["error"]["message"],
        "Session journal disagrees with the saved session"
    );
    assert!(state.active_session.is_none());
    assert_eq!(journaled_prompts(&store, &session_id), ["first"]);
}

#[test]
fn another_host_resumes_a_session_from_its_journal() {
    let sink = Collected::default();
    let mut first_host = initialized_state(sink.clone(), Some(home()));
    let store = journal_store(&first_host);
    let session_id = new_session_with(
        &backend().with_journal(store.clone()),
        &mut first_host,
        &sink,
        1,
        json!({}),
    );
    finish_turn(&first_host, "first");
    drop(first_host);

    let sink = Collected::default();
    let mut second_host = initialized_state(sink.clone(), Some(home()));
    let backend = backend().with_journal(store.clone());
    let reply_1 = load(&backend, &mut second_host, &sink, 1, &session_id);

    assert!(reply_1["result"].is_object());
    let (runtime, local) = active_prompts(&second_host);
    assert_eq!(runtime, ["first"]);
    assert_eq!(local, ["first"]);
    finish_turn(&second_host, "second");
    assert_eq!(journaled_prompts(&store, &session_id), ["first", "second"]);
    block_on(backend.list_sessions(&mut second_host, &request(2, "session/list", json!({})))).unwrap();
    assert_eq!(
        response_with_id(&sink, 2)["result"]["sessions"][0]["sessionId"],
        json!(session_id)
    );
}

#[test]
fn a_session_started_before_journaling_loads_without_a_journal() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let session_id = new_session_with(&backend(), &mut state, &sink, 1, json!({}));
    finish_turn(&state, "first");
    block_on(state.release_active_session()).expect("the session releases");

    let backend = backend().with_journal(journal_store(&state));
    let reply_2 = load(&backend, &mut state, &sink, 2, &session_id);

    assert!(reply_2["result"].is_object());
    let active = state.active_session.as_ref().expect("the loaded session");
    assert!(!active.journal.is_attached());
    assert_eq!(active_prompts(&state).0, ["first"]);
}

#[test]
fn a_session_neither_record_holds_is_not_found() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend().with_journal(journal_store(&state));

    let reply = load(&backend, &mut state, &sink, 1, "session-nobody");

    assert_eq!(reply["error"]["message"], "Session not found");
}

#[test]
fn another_host_restores_a_turn_stopped_mid_tool_with_its_call_answered_as_interrupted() {
    let sink = Collected::default();
    let mut first_host = initialized_state(sink.clone(), Some(home()));
    let store = journal_store(&first_host);
    let session_id = new_session_with(
        &backend().with_journal(store.clone()),
        &mut first_host,
        &sink,
        1,
        json!({}),
    );
    finish_turn(&first_host, "first");
    // The agent stopped after the journal kept the call's intent and before
    // the call answered.
    leave_turn_open_mid_tool(&first_host, |_| {});
    drop(first_host);

    let sink = Collected::default();
    let mut second_host = initialized_state(sink.clone(), Some(home()));
    let backend = backend().with_journal(store.clone());
    let reply_1 = load(&backend, &mut second_host, &sink, 1, &session_id);

    assert!(reply_1["result"].is_object());
    assert_eq!(
        active_prompts(&second_host),
        (vec!["first".to_owned()], vec!["first".to_owned()])
    );
    let active = second_host.active_session.as_ref().expect("the loaded session");
    let resumed = active
        .latest_kernel_snapshot
        .borrow()
        .clone()
        .expect("the open turn is ready to resume");
    let open = format!("{resumed:?}");
    assert!(open.contains("mid tool"), "{open}");
    assert!(
        open.contains(trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT),
        "{open}"
    );
    let replayed = sink.frames().join("\n");
    assert!(
        replayed.contains("mid tool"),
        "the open turn is shown to the client: {replayed}"
    );
}

#[test]
fn a_prompt_after_load_is_journaled_apart_from_the_same_request_id_on_an_earlier_connection() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    Rc::get_mut(&mut state.host)
        .expect("a unique host for this test")
        .entropy = fixture::distinct_entropy();
    let store = journal_store(&state);
    let backend = backend().with_journal(store.clone());
    let session_id = new_session_with(&backend, &mut state, &sink, 1, json!({}));
    let begin = |state: &ServerState<OfflineTransport>, text: &str| {
        let active = state.active_session.as_ref().expect("an active session");
        block_on(
            active
                .journal
                .begin("3", &json!({ "prompt": [{ "type": "text", "text": text }] })),
        )
    };
    begin(&state, "first").expect("the prompt is accepted");
    finish_turn(&state, "first");
    block_on(state.release_active_session()).expect("the session releases");

    load(&backend, &mut state, &sink, 2, &session_id);

    // A later connection numbers its requests from one again.
    assert_eq!(begin(&state, "second"), Ok(()));
}

/// Leaves a turn open in the active session's journal, stopped after the
/// journal kept a call's intent and before the call answered. `adjust` edits
/// the checkpoint the journal keeps for it.
fn leave_turn_open_mid_tool(state: &ServerState<OfflineTransport>, adjust: impl FnOnce(&mut RecoveryCheckpoint)) {
    let active = state.active_session.as_ref().expect("an active session");
    let journal = active.journal.clone();
    block_on(journal.begin("2", &json!({ "prompt": [{ "type": "text", "text": "mid tool" }] })))
        .expect("the prompt is accepted");
    let turn_id = block_on(journal.state()).expect("journal state").turn_id();
    let mut checkpoint = match crashed_turn("mid tool") {
        trogonai_harness_session::event_log::Event::RecoveryCheckpointSet(set) => set.checkpoint,
        _ => unreachable!("a checkpoint event"),
    };
    checkpoint.turn_id = turn_id;
    adjust(&mut checkpoint);
    block_on(journal.progress(checkpoint, &[])).expect("progress is kept");
    let call = ToolCall::local(
        ToolCallId::new("call-1").expect("a call id"),
        ToolName::new("bash").expect("a tool name"),
        "{}".to_owned(),
    );
    block_on(journal.intent(&[call])).expect("intent is kept");
}

/// The frames the client received after the first `from`.
fn frames_after(sink: &Collected, from: usize) -> String {
    sink.frames()[from..].join("\n")
}

#[test]
fn another_host_remembers_the_operation_the_journal_holds_open() {
    let operation = trogonai_harness_types::OperationId::new("op-1").expect("an operation id");
    let fingerprint = trogonai_harness_types::ContentHash::of(b"mid tool");
    let sink = Collected::default();
    let mut first_host = initialized_state(sink.clone(), Some(home()));
    let store = journal_store(&first_host);
    let session_id = new_session_with(
        &backend().with_journal(store.clone()),
        &mut first_host,
        &sink,
        1,
        json!({}),
    );
    leave_turn_open_mid_tool(&first_host, |checkpoint| {
        checkpoint.user.operations.push(trogonai_harness_types::TurnOperation {
            id: operation.clone(),
            fingerprint,
            answer: None,
        });
    });
    drop(first_host);

    let sink = Collected::default();
    let mut second_host = initialized_state(sink.clone(), Some(home()));
    load(&backend().with_journal(store), &mut second_host, &sink, 1, &session_id);

    let active = second_host.active_session.as_ref().expect("the loaded session");
    // A retry of the open turn's prompt resumes it rather than running it again.
    assert_eq!(
        block_on(trogonai_harness_contracts::ExecutionPolicy::admit(
            &*active.execution_policy,
            &operation,
            fingerprint,
        )),
        Ok(trogonai_harness_contracts::ExecutionAdmission::Resume)
    );
}

#[test]
fn reloading_the_active_session_shows_the_turn_its_journal_holds_open() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend().with_journal(journal_store(&state));
    let session_id = new_session_with(&backend, &mut state, &sink, 1, json!({}));
    finish_turn(&state, "first");
    leave_turn_open_mid_tool(&state, |_| {});
    let before = sink.frames().len();

    let reply_2 = load(&backend, &mut state, &sink, 2, &session_id);

    assert!(reply_2["result"].is_object());
    let replayed = frames_after(&sink, before);
    assert!(replayed.contains("mid tool"), "the open turn is shown: {replayed}");
}

#[test]
fn a_loaded_session_shows_the_open_turn_as_its_journal_holds_it() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone(), Some(home()));
    let backend = backend().with_journal(journal_store(&state));
    let session_id = new_session_with(&backend, &mut state, &sink, 1, json!({}));
    finish_turn(&state, "first");
    // The local record kept the turn's start; the journal kept it further on.
    commit_on_active_log(&state, crashed_turn("mid tool"));
    leave_turn_open_mid_tool(&state, |checkpoint| {
        checkpoint.assistant_source = DurableBytes::new(b"progress only the journal kept".to_vec());
    });
    block_on(state.release_active_session()).expect("the session releases");
    let before = sink.frames().len();

    let reply_2 = load(&backend, &mut state, &sink, 2, &session_id);

    assert!(reply_2["result"].is_object());
    let replayed = frames_after(&sink, before);
    assert!(
        replayed.contains("progress only the journal kept"),
        "the journal's open turn is shown: {replayed}"
    );
}

#[test]
fn only_a_session_stored_nowhere_here_is_rebuilt_from_its_journal() {
    let missing = ExternalPromptError::Resume(WritableResumeError::Open(SessionOpenError::NotFound));
    // Answered as not found, but the session may still be on disk.
    let unrecognized = ExternalPromptError::Resume(WritableResumeError::TargetChanged);

    assert!(stored_nothing(&missing));
    assert!(matches!(LoadFailure::of(&unrecognized), LoadFailure::NotFound));
    assert!(!stored_nothing(&unrecognized));
}
