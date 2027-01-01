//! Unit tests.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;

use super::*;
use crate::core::trogonstack::trogonai::host_tools::ToolResult;
use crate::core::trogonstack::trogonai_tool::types::{ContentHash, FileRead, ReadCoverage};

struct OpeningUrl;
#[derive(Default)]
struct RecordingClipboard(Mutex<Vec<String>>);

#[async_trait]
impl trogonai_harness_host::Clipboard for RecordingClipboard {
    async fn copy(&self, text: &str) -> Result<(), trogonai_harness_host::ClipboardError> {
        self.0.lock().expect("clipboard lock").push(text.to_owned());
        Ok(())
    }
}

impl NativeUrlOpener for OpeningUrl {
    fn open(&self, _url: String) -> core::trogonstack::trogonai::url_opener::OpenOutcome {
        core::trogonstack::trogonai::url_opener::OpenOutcome::Opened
    }
}

struct Workspace;

impl NativeWorkspaceExecutor for Workspace {
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Ok(Some(core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: "/work".to_owned(),
            cwd: "/work".to_owned(),
            home: "/home/test".to_owned(),
            git_available: true,
            ephemeral: false,
            permission: core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        }))
    }

    fn execute(
        &self,
        _command: String,
        _timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Err(core::trogonstack::trogonai::workspace::WorkspaceError::Failed)
    }
}

/// A workspace whose commands all succeed with no output, for tests of the
/// host's own tool broker rather than of what a command does.
struct SucceedingWorkspace;

impl NativeWorkspaceExecutor for SucceedingWorkspace {
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Ok(None)
    }

    fn execute(
        &self,
        _command: String,
        _timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        let empty = || core::trogonstack::trogonai::workspace::CapturedOutput {
            bytes: Vec::new(),
            total_bytes: 0,
            truncated: false,
        };
        Ok(core::trogonstack::trogonai::workspace::CommandResult {
            exit_code: 0,
            stdout: empty(),
            stderr: empty(),
        })
    }
}

struct ExecutionGuard(Arc<AtomicBool>);

impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct WaitingWorkspace {
    started: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
    observed_cancel: Arc<Mutex<Option<trogonai_harness_host::CancelToken>>>,
    observed_budget: Arc<Mutex<Option<u64>>>,
}

impl NativeWorkspaceExecutor for WaitingWorkspace {
    fn workspace_info(
        &self,
    ) -> Result<
        Option<core::trogonstack::trogonai::workspace::WorkspaceInfo>,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Ok(None)
    }

    fn execute(
        &self,
        _command: String,
        _timeout_ms: u32,
    ) -> Result<
        core::trogonstack::trogonai::workspace::CommandResult,
        core::trogonstack::trogonai::workspace::WorkspaceError,
    > {
        Err(core::trogonstack::trogonai::workspace::WorkspaceError::Failed)
    }

    fn execute_admitted(
        &self,
        request: WorkspaceProcessRequest,
    ) -> BoxFuture<
        '_,
        Result<
            core::trogonstack::trogonai::workspace::CommandResult,
            core::trogonstack::trogonai::workspace::WorkspaceError,
        >,
    > {
        let started = Arc::clone(&self.started);
        let dropped = Arc::clone(&self.dropped);
        let observed_cancel = Arc::clone(&self.observed_cancel);
        let observed_budget = Arc::clone(&self.observed_budget);
        Box::pin(async move {
            let _guard = ExecutionGuard(dropped);
            *observed_cancel.lock().expect("observed cancel lock") = Some(request.cancel.clone());
            *observed_budget.lock().expect("observed budget lock") = Some(request.max_result_bytes);
            started.store(true, Ordering::Release);
            request.cancel.cancelled().await;
            Err(core::trogonstack::trogonai::workspace::WorkspaceError::Cancelled)
        })
    }
}

#[test]
fn isolated_session_policy_keeps_other_host_services_denied() {
    let policy = IsolatedTerminalPolicy(Arc::new(NativeTerminal::new()));
    assert!(policy.terminal().is_some());
    assert!(policy.session_access().is_ok());
    assert!(policy.config_access().is_err());
    assert!(policy.history_access().is_err());
    assert!(policy.oauth_access().is_err());
    assert!(policy.result_store_access().is_err());
    assert!(policy.clipboard_access().is_err());
    assert!(policy.workspace_info().expect("workspace query").is_none());
    assert!(policy.list_tools().is_err());
    assert!(policy.execute("pwd".to_owned(), 1_000).is_err());
}

#[test]
fn native_policy_grants_storage_but_denies_optional_capabilities() {
    let policy = NativeHostPolicy::default();

    assert!(policy.config_access().is_ok());
    assert!(policy.session_access().is_ok());
    assert!(policy.oauth_access().is_ok());
    assert!(policy.history_access().is_ok());
    assert!(policy.result_store_access().is_ok());
    assert_eq!(
        policy.clipboard_access(),
        Err(core::trogonstack::trogonai::clipboard::ClipboardError::Denied)
    );
    assert_eq!(
        policy.open_url("https://example.com".to_owned()),
        core::trogonstack::trogonai::url_opener::OpenOutcome::Denied
    );
    assert!(matches!(
        policy.execute("pwd".to_owned(), 1_000),
        Err(core::trogonstack::trogonai::workspace::WorkspaceError::Denied)
    ));
    assert!(policy.list_tools().expect("no file tools").is_empty());
}

#[test]
fn in_memory_policy_names_the_workspace_its_store_authorizes() {
    let policy = InMemoryPolicy;
    let workspace = policy
        .workspace_info()
        .expect("workspace info")
        .expect("in-memory workspace");

    assert_eq!(workspace.root, "/workspace");
    assert!(matches!(
        policy.execute("pwd".to_owned(), 1_000),
        Err(core::trogonstack::trogonai::workspace::WorkspaceError::Denied)
    ));
}

#[test]
fn native_policy_enables_only_requested_capabilities() {
    let clipboard = Arc::new(RecordingClipboard::default());
    let policy = NativeHostPolicy::new(
        NativeCapabilityOptions::default()
            .with_clipboard(clipboard.clone())
            .with_url_opener(Arc::new(OpeningUrl)),
    );

    assert!(policy.clipboard_access().is_ok());
    assert_eq!(
        policy.clipboard_read(None),
        Err(core::trogonstack::trogonai::clipboard::ClipboardError::Unavailable)
    );
    assert_eq!(policy.clipboard_write("copied".to_owned()), Ok(None));
    assert_eq!(clipboard.0.lock().expect("clipboard lock").as_slice(), ["copied"]);
    assert_eq!(
        policy.open_url("https://example.com".to_owned()),
        core::trogonstack::trogonai::url_opener::OpenOutcome::Opened
    );
    assert!(matches!(
        policy.execute("pwd".to_owned(), 1_000),
        Err(core::trogonstack::trogonai::workspace::WorkspaceError::Denied)
    ));
}

#[test]
fn discovery_reports_only_backed_native_capabilities() {
    let clipboard = Arc::new(RecordingClipboard::default());
    let mut state = HostState::native(
        HostStores::in_memory(),
        NativeCapabilityOptions::default()
            .with_clipboard(clipboard)
            .with_url_opener(Arc::new(OpeningUrl))
            .with_workspace_executor(Arc::new(Workspace)),
    );
    state.activate_profile(ComponentProfile::Terminal);
    let catalog = state.capability_catalog();

    for available in [
        Capability::ClipboardRead,
        Capability::ClipboardWrite,
        Capability::UrlOpen,
        Capability::WorkspaceInfo,
        Capability::WorkspaceExecute,
    ] {
        assert!(catalog.declared(available));
        assert!(catalog.granted(available));
        assert!(catalog.available(available));
    }
    for unavailable in [
        Capability::Terminal,
        Capability::OutboundHttp,
        Capability::SkillService,
        Capability::MemoryService,
        Capability::WebSearch,
        Capability::WebFetch,
    ] {
        assert!(!catalog.available(unavailable));
    }

    let wit_catalog =
        <HostState as core::trogonstack::trogonai_invocation::capability_discovery::Host>::catalog(&mut state);
    assert_eq!(wit_catalog.generation, catalog.epoch().get());
    assert!(wit_catalog.operations.iter().any(|operation| {
        operation.operation == core::trogonstack::trogonai_invocation::types::Capability::WorkspaceExecute
            && operation.declared
            && operation.granted
            && operation.available
    }));
    assert!(wit_catalog.operations.iter().any(|operation| {
        operation.operation == core::trogonstack::trogonai_invocation::types::Capability::SkillService
            && !operation.declared
            && !operation.granted
            && !operation.available
    }));
}

#[test]
fn profile_activation_preserves_only_declared_grants() {
    let mut state = HostState::in_memory();
    assert!(!state.capability_catalog().declared(Capability::OauthStore));

    state.activate_profile(ComponentProfile::Terminal);

    let terminal = state.capability_catalog();
    assert!(!terminal.declared(Capability::OauthStore));
    assert!(!terminal.available(Capability::OauthStore));
    assert!(!terminal.available(Capability::SkillService));
}

#[test]
fn host_state_availability_and_revocation_invalidate_discovery() {
    let mut state = HostState::in_memory();
    let initial = state.capability_catalog();
    assert!(initial.available(Capability::ConfigStore));

    state
        .set_capability_availability(Capability::ConfigStore, false)
        .expect("configured store grant");
    let disabled = state.capability_catalog();
    assert!(disabled.granted(Capability::ConfigStore));
    assert!(!disabled.available(Capability::ConfigStore));
    assert!(!initial.is_current(&state.authority));

    state
        .revoke_capability(Capability::ConfigStore)
        .expect("declared capability");
    let revoked = state.capability_catalog();
    assert!(!revoked.granted(Capability::ConfigStore));
    assert!(!disabled.is_current(&state.authority));
}

fn admitted_file_call(input_json: &str) -> core::trogonstack::trogonai::host_tools::ToolCall {
    core::trogonstack::trogonai::host_tools::ToolCall {
        session_id: "session".to_owned(),
        turn_id: 7,
        id: "q-call".to_owned(),
        name: "read_file".to_owned(),
        input_json: input_json.to_owned(),
        workspace_ids: vec!["workspace-0".to_owned()],
        input_byte_length: u64::try_from(input_json.len()).expect("input length"),
        max_result_bytes: 1024,
        deadline_after_nanos: None,
        cancelled: false,
        replay_policy: crate::core::trogonstack::trogonai_tool::types::HostReplayPolicy::Never,
        metadata: Vec::new(),
    }
}

fn admitted_workspace_call(id: &str) -> core::trogonstack::trogonai::host_tools::ToolCall {
    let input_json = r#"{"command":"sleep 30","timeoutMs":30000}"#.to_owned();
    core::trogonstack::trogonai::host_tools::ToolCall {
        session_id: "session".to_owned(),
        turn_id: 7,
        id: id.to_owned(),
        name: native_host_tools::WORKSPACE_EXECUTE.to_owned(),
        input_byte_length: u64::try_from(input_json.len()).expect("input length"),
        input_json,
        workspace_ids: vec!["workspace-0".to_owned()],
        max_result_bytes: 97,
        deadline_after_nanos: Some(Duration::from_secs(30).as_nanos() as u64),
        cancelled: false,
        replay_policy: crate::core::trogonstack::trogonai_tool::types::HostReplayPolicy::Never,
        metadata: Vec::new(),
    }
}

#[test]
fn guest_replay_requests_cannot_override_non_replayable_host_descriptors() {
    let state = HostState::with_policy(NativeHostPolicy::new(
        NativeCapabilityOptions::default().with_workspace_executor(Arc::new(SucceedingWorkspace)),
    ))
    .with_available_capabilities([Capability::ToolCall]);
    assert!(state.capability_catalog().granted(Capability::ToolCall));
    assert!(state.capability_catalog().available(Capability::ToolCall));
    let mut request = admitted_workspace_call("q-call");
    request.replay_policy = core::trogonstack::trogonai_tool::types::HostReplayPolicy::Idempotent;
    assert!(matches!(
        futures_executor::block_on(state.call_host_tool(request)),
        Err(core::trogonstack::trogonai::host_tools::ToolError::Denied)
    ));
}

fn waiting_workspace() -> (Arc<WaitingWorkspace>, Arc<AtomicBool>, Arc<AtomicBool>) {
    let started = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    (
        Arc::new(WaitingWorkspace {
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
            observed_cancel: Arc::new(Mutex::new(None)),
            observed_budget: Arc::new(Mutex::new(None)),
        }),
        started,
        dropped,
    )
}

fn wait_until_started(started: &AtomicBool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !started.load(Ordering::Acquire) {
        assert!(std::time::Instant::now() < deadline, "executor did not start");
        std::thread::yield_now();
    }
}

#[test]
fn host_shutdown_cancels_an_admitted_workspace_process() {
    let (executor, started, dropped) = waiting_workspace();
    let observed_cancel = Arc::clone(&executor.observed_cancel);
    let observed_budget = Arc::clone(&executor.observed_budget);
    let mut state = HostState::native(
        HostStores::in_memory(),
        NativeCapabilityOptions::default().with_workspace_executor(executor),
    );
    state.activate_profile(ComponentProfile::Core);
    let call = state.call_host_tool(admitted_workspace_call("workspace-shutdown"));
    let worker = std::thread::spawn(move || futures_executor::block_on(call));
    wait_until_started(&started);
    drop(state);

    assert!(matches!(
        worker.join().expect("workspace worker"),
        Err(core::trogonstack::trogonai::host_tools::ToolError::Cancelled)
    ));
    assert!(dropped.load(Ordering::Acquire));
    assert_eq!(*observed_budget.lock().expect("observed budget lock"), Some(97));
    assert!(
        observed_cancel
            .lock()
            .expect("observed cancel lock")
            .as_ref()
            .is_some_and(trogonai_harness_host::CancelToken::is_cancelled)
    );
}

#[test]
fn permission_revocation_cancels_an_admitted_workspace_process() {
    let (executor, started, dropped) = waiting_workspace();
    let mut state = HostState::native(
        HostStores::in_memory(),
        NativeCapabilityOptions::default().with_workspace_executor(executor),
    );
    state.activate_profile(ComponentProfile::Core);
    let call = state.call_host_tool(admitted_workspace_call("workspace-revoked"));
    let worker = std::thread::spawn(move || futures_executor::block_on(call));
    wait_until_started(&started);

    state
        .revoke_capability(Capability::ToolCall)
        .expect("active tool call grant");

    assert!(matches!(
        worker.join().expect("workspace worker"),
        Err(core::trogonstack::trogonai::host_tools::ToolError::Cancelled)
    ));
    assert!(dropped.load(Ordering::Acquire));
}

#[test]
fn dropping_an_admitted_call_drops_and_cancels_the_workspace_process() {
    let (executor, started, dropped) = waiting_workspace();
    let observed_cancel = Arc::clone(&executor.observed_cancel);
    let mut state = HostState::native(
        HostStores::in_memory(),
        NativeCapabilityOptions::default().with_workspace_executor(executor),
    );
    state.activate_profile(ComponentProfile::Core);
    let mut call = state.call_host_tool(admitted_workspace_call("workspace-drop"));
    let waker = futures_util::task::noop_waker();
    let mut context = Context::from_waker(&waker);
    assert!(matches!(Pin::new(&mut call).poll(&mut context), Poll::Pending));
    wait_until_started(&started);
    let cancel = observed_cancel
        .lock()
        .expect("observed cancel lock")
        .clone()
        .expect("observed cancel token");

    drop(call);

    assert!(dropped.load(Ordering::Acquire));
    assert!(cancel.is_cancelled());
}

#[test]
fn typed_result_evidence_is_validated_and_counted_against_the_result_budget() {
    let result = ToolResult {
        call_id: "c".to_owned(),
        is_error: false,
        content: Vec::new(),
        spill: None,
        touched_paths: vec!["src/main.rs".to_owned()],
        coverage: Some(ReadCoverage::FileShown),
        read: Some(FileRead {
            path: "src/main.rs".to_owned(),
            modified_unix_millis: Some(1),
            content_hash: ContentHash { sha256: vec![7; 32] },
        }),
        usage: None,
        metadata: Vec::new(),
    };

    assert_eq!(validated_tool_result_bytes(&result), Some(55));
    let mut malformed = result.clone();
    malformed
        .read
        .as_mut()
        .expect("read evidence")
        .content_hash
        .sha256
        .pop();
    assert_eq!(validated_tool_result_bytes(&malformed), None);

    let mut bad_media = result.clone();
    bad_media
        .content
        .push(core::trogonstack::trogonai::host_tools::RichContent::Image(
            core::trogonstack::trogonai::host_tools::ImageContent {
                media_type: "not a type".to_owned(),
                data: vec![1],
                alt: None,
            },
        ));
    assert_eq!(validated_tool_result_bytes(&bad_media), None);

    let mut bad_path = result.clone();
    bad_path.touched_paths.push("src/\u{0000}main.rs".to_owned());
    assert_eq!(validated_tool_result_bytes(&bad_path), None);
}

#[test]
fn host_tool_broker_revalidates_identity_limits_cancellation_and_authority() {
    let mut state = HostState::native(
        HostStores::in_memory(),
        NativeCapabilityOptions::default().with_workspace_executor(Arc::new(SucceedingWorkspace)),
    );
    state.activate_profile(ComponentProfile::Core);

    let request = admitted_workspace_call("q-call");
    assert!(futures_executor::block_on(state.call_host_tool(request.clone())).is_ok());
    assert!(matches!(
        futures_executor::block_on(state.call_host_tool(request.clone())),
        Err(core::trogonstack::trogonai::host_tools::ToolError::InvalidRequest)
    ));

    let mut cancelled = request.clone();
    cancelled.id = "call-cancelled".to_owned();
    cancelled.cancelled = true;
    assert!(matches!(
        futures_executor::block_on(state.call_host_tool(cancelled)),
        Err(core::trogonstack::trogonai::host_tools::ToolError::Cancelled)
    ));

    let mut changed = request.clone();
    changed.id = "call-changed".to_owned();
    changed.input_byte_length += 1;
    assert!(matches!(
        futures_executor::block_on(state.call_host_tool(changed)),
        Err(core::trogonstack::trogonai::host_tools::ToolError::InvalidRequest)
    ));

    let mut expired = request.clone();
    expired.id = "call-expired".to_owned();
    expired.deadline_after_nanos = Some(0);
    assert!(matches!(
        futures_executor::block_on(state.call_host_tool(expired)),
        Err(core::trogonstack::trogonai::host_tools::ToolError::Deadline)
    ));

    let mut too_small = request.clone();
    too_small.id = "call-too-small".to_owned();
    too_small.max_result_bytes = 1;
    assert!(matches!(
        futures_executor::block_on(state.call_host_tool(too_small)),
        Err(core::trogonstack::trogonai::host_tools::ToolError::Failed)
    ));

    state
        .revoke_capability(Capability::ToolCall)
        .expect("active tool-call grant");
    let mut revoked = request;
    revoked.id = "call-revoked".to_owned();
    assert!(matches!(
        futures_executor::block_on(state.call_host_tool(revoked)),
        Err(core::trogonstack::trogonai::host_tools::ToolError::Denied)
    ));
}

#[test]
fn dropping_host_state_cancels_active_invocations() {
    let mut state = HostState::native(
        HostStores::in_memory(),
        NativeCapabilityOptions::default().with_workspace_executor(Arc::new(SucceedingWorkspace)),
    );
    state.activate_profile(ComponentProfile::Core);
    let registry = state.invocations.clone();
    let invocation = registry
        .begin(
            InvocationInput {
                session: "session".to_owned(),
                turn: 7,
                call: Some("q-call".to_owned()),
                workspaces: vec!["workspace-0".to_owned()],
                max_input_bytes: 1,
                max_result_bytes: 1,
                deadline_after: None,
            },
            &state.authority,
            Capability::ToolCall,
        )
        .expect("active invocation");

    drop(state);

    assert_eq!(
        invocation.ensure_live(&CapabilityAuthority::new(ComponentProfile::Core)),
        Err(InvocationError::Cancelled)
    );
}

#[test]
fn a_guest_trap_drops_the_host_and_cancels_the_live_invocation() {
    let engine = wasmtime::Engine::default();
    let mut linker = wasmtime::Linker::new(&engine);
    let held = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&held);
    linker
        .func_wrap("host", "hold", move |caller: wasmtime::Caller<'_, HostState>| {
            let state = caller.data();
            let invocation = state
                .invocations
                .begin(
                    InvocationInput {
                        session: "session".to_owned(),
                        turn: 3,
                        call: Some("call-trap".to_owned()),
                        workspaces: vec!["workspace-0".to_owned()],
                        max_input_bytes: 1,
                        max_result_bytes: 1,
                        deadline_after: None,
                    },
                    &state.authority,
                    Capability::ToolCall,
                )
                .expect("the host mints the invocation before the guest traps");
            *slot.lock().expect("held token") = Some(invocation.cancel_token());
            std::mem::forget(invocation);
        })
        .expect("host function");
    let module = wasmtime::Module::new(
        &engine,
        wat::parse_str(
            r#"
                (module
                  (import "host" "hold" (func $hold))
                  (func (export "run")
                    call $hold
                    unreachable)
                )
                "#,
        )
        .expect("wat"),
    )
    .expect("module");
    let state = HostState::denied().with_available_capabilities([Capability::ToolCall]);
    let mut store = wasmtime::Store::new(&engine, state);
    let instance = linker.instantiate(&mut store, &module).expect("instance");
    let run = instance.get_typed_func::<(), ()>(&mut store, "run").expect("run");
    let trapped = run.call(&mut store, ()).expect_err("the guest traps");
    assert!(format!("{trapped:#}").contains("unreachable"), "{trapped:#}");
    drop(store);
    assert!(
        held.lock()
            .expect("held token")
            .as_ref()
            .expect("the host call ran")
            .is_cancelled()
    );
}

#[test]
fn workspace_info_and_execute_share_one_capability_gate() {
    let policy = NativeHostPolicy::new(NativeCapabilityOptions::default().with_workspace_executor(Arc::new(Workspace)));

    assert_eq!(
        policy
            .workspace_info()
            .expect("workspace info")
            .expect("enabled workspace")
            .root,
        "/work"
    );
    assert!(matches!(
        policy.execute("pwd".to_owned(), 1_000),
        Err(core::trogonstack::trogonai::workspace::WorkspaceError::Failed)
    ));
    let tools = policy.list_tools().expect("tools");
    assert!(
        tools
            .iter()
            .any(|tool| tool.name == native_host_tools::WORKSPACE_EXECUTE)
    );
    assert!(!tools.iter().any(|tool| tool.name == "read_file"));
    assert!(!tools.iter().any(|tool| tool.name == "write_file"));
    assert_eq!(
        policy
            .call_tool(core::trogonstack::trogonai::host_tools::ToolCall {
                session_id: "session".to_owned(),
                turn_id: 1,
                id: "call".to_owned(),
                name: "read_file".to_owned(),
                input_json: r#"{"path":"README.md"}"#.to_owned(),
                workspace_ids: vec!["workspace-0".to_owned()],
                input_byte_length: 20,
                max_result_bytes: 1024,
                deadline_after_nanos: None,
                cancelled: false,
                replay_policy: crate::core::trogonstack::trogonai_tool::types::HostReplayPolicy::Never,
                metadata: Vec::new(),
            })
            .err(),
        Some(core::trogonstack::trogonai::host_tools::ToolError::Denied)
    );
}

#[test]
fn the_host_serves_no_file_tool_of_its_own() {
    let policy = NativeHostPolicy::new(
        NativeCapabilityOptions::default().with_workspace_executor(Arc::new(SucceedingWorkspace)),
    );
    let tools = policy.list_tools().expect("tools");
    assert_eq!(
        tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        [native_host_tools::WORKSPACE_EXECUTE],
        "reading and writing files are tool components, not host tools"
    );
    assert!(matches!(
        policy.call_tool(admitted_file_call(r#"{"path":"note.txt"}"#)),
        Err(core::trogonstack::trogonai::host_tools::ToolError::Denied)
    ));
}
