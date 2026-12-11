use super::*;
use std::sync::Mutex;
use trogonai_harness_acp::worker_handoff::{WorkerInbox, WorkerSession};
use trogonai_harness_agent::portable_journal::{InputDisposition, JournalInputId, JournalState};
use trogonai_harness_contracts::tool::{Tool, ToolContext, ToolError, ToolOutcome, ToolSpec};
use trogonai_harness_host::{Capabilities, Host, NoUrlOpener};
use trogonai_harness_host_native::{NativeDirectoryTree, fs::NativeFileSystem};
use trogonai_harness_tooling::{Mode, Modes, Registry};
use trogonai_harness_types::{Message, ModeId, ToolCall, ToolCallId, ToolName, ToolStatus};

const SOURCE: &str = "public-recorded-read-sentinel";
const ANSWER: &str = "continued-from-recorded-read";

/// A read-only `read_file` that counts its calls, so a test can tell a
/// recorded read was not run again. It reads through the host; what is
/// under test is the recorded-read profile, not how a read tool reads.
struct Read {
    spec: ToolSpec,
    calls: AtomicUsize,
}

#[async_trait(?Send)]
impl Tool for Read {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let path = arguments["path"]
            .as_str()
            .ok_or_else(|| ToolError::InvalidArguments("path is required".to_owned()))?;
        let root = context
            .workspace_roots
            .first()
            .ok_or_else(|| ToolError::Failed("no workspace".to_owned()))?;
        let bytes = context
            .host
            .files()
            .read(&root.join(path))
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok(ToolOutcome::text(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

struct Reader {
    capture: bool,
    binding: Option<HostProviderBinding>,
    call: ToolCall,
    requests: AtomicUsize,
    recorded_messages: Mutex<Option<Vec<Message>>>,
}

fn recorded_result(messages: &[Message], call: &ToolCall) {
    assert_eq!(
        messages
            .iter()
            .filter(|message| matches!(message,
                Message::Assistant { tool_calls, .. } if tool_calls.contains(call)
            ))
            .count(),
        1,
        "the actual original tool call must reach the provider once"
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| matches!(message,
                Message::ToolResult { tool_call_id, tool_name, content, status: ToolStatus::Success, .. }
                    if tool_call_id == &call.id && tool_name == &call.name && content.contains(SOURCE)
            ))
            .count(),
        1,
        "one actual successful native read must reach the provider"
    );
}

#[async_trait]
impl StreamProvider for Reader {
    fn host_binding(&self) -> Option<HostProviderBinding> {
        self.binding
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![
            ModelId::new("offline/r-model").unwrap(),
            ModelId::new("offline/model-b").unwrap(),
        ])
    }
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(request.model.as_str(), "offline/r-model");
        let index = self.requests.fetch_add(1, Ordering::SeqCst);
        if self.capture && index == 0 {
            return Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
                Box::new(ProviderCompletion {
                    finish_reason: Some(FinishReason::ToolCalls),
                    tool_calls: vec![self.call.clone()],
                    ..ProviderCompletion::default()
                }),
            ))])));
        }
        assert_eq!(index, usize::from(self.capture), "no provider redispatch");
        recorded_result(&request.messages, &self.call);
        self.recorded_messages.lock().unwrap().replace(request.messages);
        if self.capture {
            return std::future::pending().await;
        }
        Ok(Box::pin(futures_util::stream::iter([
            Ok(StreamEvent::Content(ANSWER.to_owned())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some(ANSWER.to_owned()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

fn reader(capture: bool, binding: Option<HostProviderBinding>, call: &ToolCall) -> Arc<Reader> {
    Arc::new(Reader {
        capture,
        binding,
        call: call.clone(),
        requests: AtomicUsize::new(0),
        recorded_messages: Mutex::new(None),
    })
}

fn read() -> Arc<Read> {
    Arc::new(Read {
        spec: ToolSpec {
            name: ToolName::new("read_file").unwrap(),
            description: "Reads a workspace file.".to_owned(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
            }),
            risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
            permission_target: trogonai_harness_contracts::PermissionTarget::PathExisting,
            permission_category: None,
        },
        calls: AtomicUsize::new(0),
    })
}

fn configured(
    root: &Root,
    model: Arc<dyn StreamProvider>,
    tool: Arc<Read>,
    route: ProviderId,
    selected: &str,
) -> ServerState<OfflineTransport> {
    let mut current = state(model, route, selected);
    let workspace = root.path.join("workspace");
    let cfg = Rc::get_mut(&mut current.cfg).unwrap();
    let mode = ModeId::new("recorded-read-only").unwrap();
    cfg.mode_registry = Modes::new(
        mode.clone(),
        ReadOnlyTools::only([ToolName::new("read_file").unwrap()]),
        [Mode::new(mode, "Recorded read")
            .confirming(trogonai_harness_contracts::PermissionMode::Auto)
            .reading_only()],
    );
    cfg.tool_registry = Registry::new().with(tool).unwrap();
    cfg.allow_native_tools = true;
    cfg.workspace_root_override = Some(workspace.clone());
    cfg.saved_directories_suppressed = true;
    let files = Arc::new(NativeFileSystem);
    let host = Rc::get_mut(&mut current.host).unwrap();
    host.clock = root.clock.clone();
    host.files = files.clone();
    host.platform = Host::builder(
        Capabilities::SANDBOXED,
        root.clock.clone(),
        files,
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_directories(Arc::new(NativeDirectoryTree::new()))
    .with_working_directory(workspace)
    .build();
    current
}

struct RetainedRoot(Option<Root>);

impl std::ops::Deref for RetainedRoot {
    type Target = Root;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("recorded fixture root")
    }
}

impl Drop for RetainedRoot {
    fn drop(&mut self) {
        if std::thread::panicking()
            && let Some(root) = self.0.take()
        {
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!("RECORDED_READ_RETAINED_NATIVE_ROOT={}\n", root.path.display()),
            );
            std::mem::forget(root);
        }
    }
}

struct Recorded {
    root: RetainedRoot,
    sessions: Sessions,
    session: SessionId,
    previous: WorkerClaim,
    call: ToolCall,
    before: JournalState,
}

async fn capture_read() -> Recorded {
    let root = Root::new();
    let workspace = root.path.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let path = workspace.join("evidence.txt");
    std::fs::write(&path, SOURCE).unwrap();
    let call = ToolCall::local(
        ToolCallId::new("recorded-read").unwrap(),
        ToolName::new("read_file").unwrap(),
        serde_json::json!({"path": path.to_str().unwrap()}).to_string(),
    );
    let model = reader(true, None, &call);
    let weak = Arc::downgrade(&model);
    let tool = read();
    let sessions = Sessions::default();
    let runtime = SessionRuntime::open(
        configured(
            &root,
            model.clone(),
            tool.clone(),
            ProviderId::Gateway,
            "offline/r-model",
        ),
        Rc::new(WasmSessionBackend::new(sessions.clone())),
        Rc::new(AcpPromptHandler),
    )
    .await
    .unwrap();
    let session = runtime.id().clone();
    let store = root.store();
    WorkerInbox::new(store.clone(), journal_id())
        .enqueue(
            JournalInputId::new("recorded-read-input").unwrap(),
            "Read evidence.txt, then finish.",
            &[],
        )
        .await
        .unwrap();
    let worker = WorkerSession::claim(runtime, store.clone(), request("first", None))
        .await
        .unwrap();
    let previous = worker.claim_receipt().clone();
    let mut task = worker.run().await.unwrap();
    let start = Instant::now();
    for attempt in 0..4096 {
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                .is_pending()
        );
        if model.recorded_messages.lock().unwrap().is_some() {
            break;
        }
        assert!(
            attempt < 4095 && start.elapsed() < Duration::from_secs(10),
            "actual recorded native read did not reach the provider"
        );
    }
    assert_eq!(model.requests.load(Ordering::SeqCst), 2);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 1);
    let before = WorkerInbox::new(store.clone(), journal_id()).reconnect().await.unwrap();
    let open = before.open_turn().expect("genuine interrupted model turn");
    assert_eq!(open.ambiguous_calls().count(), 0);
    let saved = open.resume_checkpoint();
    assert_eq!(saved.authority.credential_source, None);
    assert_eq!(saved.authority.credential_identity, None);
    assert!(saved.attempts.outstanding_reservation());
    assert_eq!(
        saved
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_calls)
            .filter(|item| *item == &call)
            .count(),
        1
    );
    assert_eq!(before.inputs().len(), 1);
    assert_eq!(before.inputs()[0].disposition, InputDisposition::Placed);
    drop(task);
    drop(worker);
    drop(model);
    drop(store);
    assert!(weak.upgrade().is_none(), "capture provider/runtime must be torn down");
    std::fs::remove_file(&path).unwrap();
    assert!(!path.exists(), "later continuation cannot reread the source");
    Recorded {
        root: RetainedRoot(Some(root)),
        sessions,
        session,
        previous,
        call,
        before,
    }
}

async fn current(
    capture: &Recorded,
    binding: Option<HostProviderBinding>,
    route: ProviderId,
    selected: &str,
) -> (
    SessionRuntime<OfflineTransport>,
    Arc<Reader>,
    Arc<Read>,
    Arc<DurableJournalStore>,
    WorkerClaim,
) {
    let store = capture.root.store();
    let claim = store
        .claim(request("fresh", Some(capture.previous.epoch())))
        .await
        .unwrap();
    let model = reader(false, binding, &capture.call);
    let tool = read();
    let configured = configured(&capture.root, model.clone(), tool.clone(), route, selected);
    let connection = configured.connection.clone();
    let runtime = SessionRuntime::open_for_claim(
        configured,
        Rc::new(WasmSessionBackend::new(capture.sessions.clone())),
        Rc::new(AcpPromptHandler),
        &ModelPreferences::default(),
        capture.session.clone(),
        store.clone(),
        claim.clone(),
    )
    .await
    .unwrap();
    assert_eq!(connection.borrow().provider, route);
    assert_eq!(
        connection.borrow().selected_model.as_ref().map(ModelId::as_str),
        Some(selected)
    );
    assert_eq!(runtime.journal_state().await.unwrap(), capture.before);
    assert_eq!(model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
    (runtime, model, tool, store, claim)
}

async fn unchanged(runtime: &SessionRuntime<OfflineTransport>, capture: &Recorded, model: &Reader, tool: &Read) {
    assert_eq!(runtime.journal_state().await.unwrap(), capture.before);
    assert_eq!(model.requests.load(Ordering::SeqCst), 0);
    assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
}

async fn ordinary_refusal(runtime: &SessionRuntime<OfflineTransport>, capture: &Recorded, model: &Reader, tool: &Read) {
    let (_, task) = runtime.resume("unadmitted").await;
    task.expect("actual returned public resume task").await;
    let result = runtime.result("unadmitted");
    assert_eq!(result.disposition, Disposition::Rejected, "{result:?}");
    assert!(
        result
            .message
            .unwrap()
            .contains("captured provider, model, and credential authority")
    );
    unchanged(runtime, capture, model, tool).await;
}

#[test]
fn explicit_recorded_read_admission_continues_original_result_without_redispatch() {
    block_on(async {
        let capture = capture_read().await;
        let (runtime, model, tool, store, claim) =
            current(&capture, None, ProviderId::Gateway, "offline/r-model").await;
        let admitted = runtime.admit_recorded_read_resume().await;
        unchanged(&runtime, &capture, &model, &tool).await;
        assert!(
            admitted.is_ok(),
            "RECORDED_READ_EXPLICIT_ADMISSION_REQUIRED: {admitted:?}"
        );
        store.start(&claim).await.unwrap();
        let (_, task) = runtime.resume("readmitted").await;
        task.expect("admitted actual public resume task").await;
        let result = runtime.result("readmitted");
        assert_eq!(result.disposition, Disposition::Accepted, "{result:?}");
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert!(model.recorded_messages.lock().unwrap().is_some());
        assert_eq!(
            tool.calls.load(Ordering::SeqCst),
            0,
            "recorded native read must never redispatch"
        );
        let after = runtime.journal_state().await.unwrap();
        assert!(after.open_turn().is_none());
        assert_eq!(after.inputs().len(), 1);
        assert_eq!(after.inputs()[0].input, capture.before.inputs()[0].input);
        assert_eq!(after.inputs()[0].disposition, InputDisposition::Placed);
        let Some(HistoryTurn::Assistant(turn)) = after.history().last() else {
            panic!("completed assistant history required");
        };
        assert_eq!(turn.assistant, ANSWER);
    });
}

#[test]
fn ordinary_anonymous_recorded_read_keeps_captured_authority_refusal() {
    block_on(async {
        let capture = capture_read().await;
        let (runtime, model, tool, store, claim) =
            current(&capture, None, ProviderId::Gateway, "offline/r-model").await;
        store.start(&claim).await.unwrap();
        ordinary_refusal(&runtime, &capture, &model, &tool).await;
    });
}

#[test]
fn anonymous_recorded_read_cannot_be_readmitted_under_a_bound_current_provider() {
    block_on(async {
        let capture = capture_read().await;
        let (runtime, model, tool, store, claim) =
            current(&capture, Some(admitted_a()), ProviderId::Gateway, "offline/r-model").await;
        assert!(runtime.admit_recorded_read_resume().await.is_err());
        unchanged(&runtime, &capture, &model, &tool).await;
        store.start(&claim).await.unwrap();
        ordinary_refusal(&runtime, &capture, &model, &tool).await;
    });
}

#[test]
fn explicit_recorded_read_requires_the_current_model_and_route() {
    block_on(async {
        for (route, selected) in [
            (ProviderId::Gateway, "offline/model-b"),
            (ProviderId::Codex, "offline/r-model"),
        ] {
            let capture = capture_read().await;
            let (runtime, model, tool, _, _) = current(&capture, None, route, selected).await;
            assert!(runtime.admit_recorded_read_resume().await.is_err());
            unchanged(&runtime, &capture, &model, &tool).await;
        }
    });
}

#[test]
fn idle_cancellation_revokes_unconsumed_explicit_recorded_read_admission() {
    block_on(async {
        let capture = capture_read().await;
        let (runtime, model, tool, store, claim) =
            current(&capture, None, ProviderId::Gateway, "offline/r-model").await;
        runtime
            .admit_recorded_read_resume()
            .await
            .expect("working explicit admission is the cancellation regression premise");
        unchanged(&runtime, &capture, &model, &tool).await;
        runtime.cancellation_handle().cancel();
        assert!(runtime.is_cancelled(), "actual public cancellation must be observed");
        unchanged(&runtime, &capture, &model, &tool).await;
        store.start(&claim).await.unwrap();
        println!("RECORDED_READ_IDLE_CANCELLATION_AFTER_ADMISSION_PREMISE_VERIFIED");
        let (_, task) = runtime.resume("after-idle-cancellation").await;
        task.expect("actual public resume task after idle cancellation").await;
        let result = runtime.result("after-idle-cancellation");
        assert_eq!(
            result.disposition,
            Disposition::Rejected,
            "RECORDED_READ_IDLE_CANCELLATION_MUST_REVOKE_ADMISSION: {result:?}"
        );
        assert!(
            result
                .message
                .unwrap()
                .contains("captured provider, model, and credential authority")
        );
        unchanged(&runtime, &capture, &model, &tool).await;
    });
}

#[test]
fn recorded_read_admission_requires_a_confirmed_runtime_attachment() {
    block_on(async {
        let capture = capture_read().await;
        let model = reader(false, None, &capture.call);
        let tool = read();
        let runtime = SessionRuntime::load_with_preferences(
            configured(
                &capture.root,
                model.clone(),
                tool.clone(),
                ProviderId::Gateway,
                "offline/r-model",
            ),
            Rc::new(WasmSessionBackend::new(capture.sessions.clone())),
            Rc::new(AcpPromptHandler),
            &capture.session,
            &ModelPreferences::default(),
        )
        .await
        .expect("load the genuine canonical session without a claimed attachment");
        assert_eq!(runtime.id(), &capture.session);
        assert!(runtime.journal_state().await.is_none());
        assert!(runtime.admit_recorded_read_resume().await.is_err());
        assert!(runtime.journal_state().await.is_none());
        assert_eq!(model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
        let retained = WorkerInbox::new(capture.root.store(), journal_id())
            .reconnect()
            .await
            .unwrap();
        assert_eq!(retained, capture.before);
    });
}

#[test]
fn actual_claim_takeover_revokes_recorded_read_admission_before_effects() {
    block_on(async {
        let capture = capture_read().await;
        let (runtime, model, tool, store, claim) =
            current(&capture, None, ProviderId::Gateway, "offline/r-model").await;
        runtime.admit_recorded_read_resume().await.unwrap();
        unchanged(&runtime, &capture, &model, &tool).await;
        store.start(&claim).await.unwrap();
        let successor = store
            .claim(request("takeover", Some(claim.epoch())))
            .await
            .expect("actual native successor must fence the admitted owner");
        assert_ne!(successor.epoch(), claim.epoch());
        assert_eq!(
            store.check(&claim),
            Err(trogonai_harness_host::handoff::HandoffError::Fenced)
        );
        store.check(&successor).unwrap();
        let inbox = WorkerInbox::new(store.clone(), journal_id());
        assert_eq!(inbox.reconnect().await.unwrap(), capture.before);
        let (receipt, task) = runtime.resume("after-actual-takeover").await;
        assert_eq!(receipt.disposition, Disposition::Rejected, "{receipt:?}");
        assert!(task.is_none(), "fenced owner must refuse before creating a turn task");
        assert_eq!(receipt.message.as_deref(), Some("journal writer fenced"));
        assert_eq!(
            runtime.result("after-actual-takeover").disposition,
            Disposition::Unknown
        );
        assert_eq!(model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
        assert_eq!(inbox.reconnect().await.unwrap(), capture.before);
        store.check(&successor).unwrap();
    });
}

#[test]
fn acknowledged_input_append_invalidates_the_exact_recorded_read_witness() {
    block_on(async {
        let capture = capture_read().await;
        let (runtime, model, tool, store, claim) =
            current(&capture, None, ProviderId::Gateway, "offline/r-model").await;
        runtime.admit_recorded_read_resume().await.unwrap();
        unchanged(&runtime, &capture, &model, &tool).await;
        let inbox = WorkerInbox::new(store.clone(), journal_id());
        let added = JournalInputId::new("after-readmission-input").unwrap();
        assert_eq!(
            inbox
                .enqueue(added.clone(), "Keep this newly acknowledged input.", &[])
                .await
                .unwrap(),
            added,
        );
        let expected = inbox.reconnect().await.unwrap();
        assert_eq!(expected.history(), capture.before.history());
        assert_eq!(expected.open_turn(), capture.before.open_turn());
        assert_eq!(expected.inputs().len(), capture.before.inputs().len() + 1);
        assert!(expected.inputs().starts_with(capture.before.inputs()));
        let pending = expected.pending_inputs().collect::<Vec<_>>();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].input.id, added);
        assert_eq!(pending[0].disposition, InputDisposition::Pending);
        store.start(&claim).await.unwrap();
        let (_, task) = runtime.resume("after-acknowledged-input").await;
        task.expect("actual public resume task with extended journal").await;
        let result = runtime.result("after-acknowledged-input");
        assert_eq!(result.disposition, Disposition::Rejected, "{result:?}");
        assert!(
            result
                .message
                .unwrap()
                .contains("captured provider, model, and credential authority")
        );
        assert_eq!(model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(tool.calls.load(Ordering::SeqCst), 0);
        assert_eq!(runtime.journal_state().await.unwrap(), expected);
        assert_eq!(inbox.reconnect().await.unwrap(), expected);
    });
}
