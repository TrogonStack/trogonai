//! Fresh-process durable intake fixture shared by the queued intake tests.
//!
//! Each test binary includes this with `#[path]`, so an item one binary
//! does not use is not dead.
#![allow(dead_code, unused_imports)]

pub(crate) use std::collections::BTreeMap;
pub(crate) use std::future::Future;
pub(crate) use std::path::{Path, PathBuf};
pub(crate) use std::process::{Child, Command, Stdio};
pub(crate) use std::sync::Arc;
pub(crate) use std::sync::atomic::{AtomicUsize, Ordering};
pub(crate) use std::task::{Context, Poll};
pub(crate) use std::time::{Duration, Instant};

pub(crate) use async_trait::async_trait;
pub(crate) use futures_util::StreamExt;
pub(crate) use futures_util::task::noop_waker_ref;
pub(crate) use trogonai::provider::{
    EventStream, FinishReason, Message, ProviderCompletion, ProviderError, ProviderRequest,
    StreamEvent, StreamProvider, ToolCall, ToolCallId, ToolName, ToolStatus,
};
pub(crate) use trogonai::{
    Error, ModelId, Prompt, RequestId, SessionEvent, SessionId, SessionReopenError, StopReason,
    System, TurnPresentationOutcome,
};
pub(crate) use trogonai_harness_sdk_external_consumer_acceptance::typed_prompt;
pub(crate) use trogonai_native::LocalHost;

pub(crate) const FIRST: &str = "Read proof.txt once and retain the completed conversation.";
pub(crate) const SECOND: &str =
    "Use the retained conversation without reading the workspace again.";
pub(crate) const SENTINEL: &str = "canonical-completed-session-read-proof";
pub(crate) const FIRST_FINAL: &str = "first-canonical-answer";
pub(crate) const SECOND_FINAL: &str = "second-fresh-prompt-answer";
pub(crate) const CHILD_CASE: &str = "TROGONAI_AGENT_SDK_COMPLETED_CASE";
pub(crate) const CHILD_ROOT: &str = "TROGONAI_AGENT_SDK_COMPLETED_ROOT";
pub(crate) const CHILD_ID: &str = "TROGONAI_AGENT_SDK_COMPLETED_ID";
pub(crate) const CHILD_STATE: &str = "TROGONAI_AGENT_SDK_COMPLETED_STATE";
pub(crate) const CHILD_WORKSPACE: &str = "TROGONAI_AGENT_SDK_COMPLETED_WORKSPACE";
pub(crate) const CREATED: &str = "SDK_COMPLETED_SESSION=";
pub(crate) const VERIFIED: &str = "SDK_COMPLETED_CHILD_VERIFIED";
pub(crate) static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn private_directory(path: &Path) {
    std::fs::create_dir(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

pub(crate) struct Fixture(pub(crate) PathBuf);

impl Fixture {
    pub(crate) fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "trogonai-sdk-completed-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        private_directory(&root);
        for name in ["workspace", "state", "wrong-state", "home", "journal"] {
            private_directory(&root.join(name));
        }
        std::fs::write(root.join("workspace/proof.txt"), SENTINEL).unwrap();
        Self(root)
    }

    pub(crate) fn state(&self) -> PathBuf {
        self.0.join("state")
    }
    pub(crate) fn workspace(&self) -> PathBuf {
        self.0.join("workspace")
    }

    pub(crate) fn create(&self) -> SessionId {
        let output = child(self, "create", None, &self.state(), &self.workspace());
        let ids: Vec<_> = output
            .lines()
            .filter_map(|line| line.split_once(CREATED).map(|(_, id)| id.trim()))
            .collect();
        assert_eq!(
            ids.len(),
            1,
            "childA emits exactly its actual completed SessionId"
        );
        let id = SessionId::new(ids[0]).unwrap();
        assert!(
            self.state()
                .join(id.as_str())
                .join("session.json")
                .is_file(),
            "completed data must use the canonical native session directory and manifest"
        );
        assert!(!snapshot(&self.state()).is_empty());
        id
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("retained completed-session fixture: {}", self.0.display());
            return;
        }
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

pub(crate) struct OwnedChild(pub(crate) Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) fn child(
    fixture: &Fixture,
    case: &str,
    id: Option<&SessionId>,
    state: &Path,
    workspace: &Path,
) -> String {
    let sequence = NEXT.fetch_add(1, Ordering::SeqCst);
    let output = fixture.0.join(format!("{case}-{sequence}.child-output"));
    let file = std::fs::File::create(&output).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "completed_session_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_CASE, case)
        .env(CHILD_ROOT, &fixture.0)
        .env(CHILD_STATE, state)
        .env(CHILD_WORKSPACE, workspace)
        .env("HOME", fixture.0.join("home"))
        .env_remove("TROGONAI_AGENT_HOME")
        .env_remove(CHILD_ID)
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .current_dir(&fixture.0);
    if let Some(id) = id {
        command.env(CHILD_ID, id.as_str());
    }
    let mut owned = OwnedChild(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = owned.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "owned SDK child exceeded existing60second process bound"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        std::fs::metadata(&output).unwrap().len() <= 1024 * 1024,
        "bounded child evidence"
    );
    let output = std::fs::read_to_string(output).unwrap();
    assert!(status.success(), "SDK child {case} failed: {output}");
    assert!(
        output.contains(VERIFIED),
        "child must reach its actual acceptance marker: {output}"
    );
    assert!(
        std::fs::read_dir(fixture.0.join("home"))
            .unwrap()
            .next()
            .is_none(),
        "explicit state authority must not create a default home profile"
    );
    output
}

pub(crate) fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>, total: &mut usize) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let kind = std::fs::symlink_metadata(&path).unwrap();
            assert!(
                !kind.file_type().is_symlink(),
                "test-owned canonical snapshot cannot follow links"
            );
            if kind.is_dir() {
                walk(root, &path, out, total);
            } else {
                assert!(kind.is_file() && kind.len() <= 16 * 1024 * 1024);
                let bytes = std::fs::read(&path).unwrap();
                *total += bytes.len();
                assert!(
                    *total <= 32 * 1024 * 1024,
                    "bounded native state inspection"
                );
                out.insert(path.strip_prefix(root).unwrap().to_owned(), bytes);
            }
        }
    }
    let mut out = BTreeMap::new();
    let mut total = 0;
    walk(root, root, &mut out, &mut total);
    out
}

pub(crate) fn copy_tree(source: &Path, target: &Path) {
    private_directory(target);
    for entry in std::fs::read_dir(source).unwrap() {
        let path = entry.unwrap().path();
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        assert!(!metadata.file_type().is_symlink());
        let destination = target.join(path.file_name().unwrap());
        if metadata.is_dir() {
            copy_tree(&path, &destination);
        } else {
            assert!(metadata.is_file());
            std::fs::copy(&path, destination).unwrap();
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ProviderMode {
    Create,
    Continue,
    Forbid,
}

pub(crate) struct Provider {
    pub(crate) mode: ProviderMode,
    pub(crate) calls: AtomicUsize,
    pub(crate) proof: PathBuf,
}

impl Provider {
    pub(crate) fn new(mode: ProviderMode, root: &Path) -> Arc<Self> {
        Arc::new(Self {
            mode,
            calls: AtomicUsize::new(0),
            proof: root.join("actual-history-prefix.proof"),
        })
    }
    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

pub(crate) fn text(text: &str) -> EventStream {
    Box::pin(futures_util::stream::iter([
        Ok(StreamEvent::Content(text.to_owned())),
        Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(text.to_owned()),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        }))),
    ]))
}

pub(crate) fn conversation(request: &ProviderRequest) -> Vec<&Message> {
    request
        .messages
        .iter()
        .filter(|message| {
            matches!(
                message,
                Message::User { .. } | Message::Assistant { .. } | Message::ToolResult { .. }
            )
        })
        .collect()
}

#[async_trait]
impl StreamProvider for Provider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request.model.as_str(), "gpt-4");
        assert!(
            request
                .tools
                .iter()
                .any(|tool| tool.name.as_str() == "read_file")
        );
        assert!(
            !request
                .tools
                .iter()
                .any(|tool| matches!(tool.name.as_str(), "write_file" | "edit_file" | "shell"))
        );
        let messages = conversation(&request);
        match (self.mode, index) {
            (ProviderMode::Create, 0) => {
                assert_eq!(messages.len(), 1);
                assert!(
                    matches!(messages[0],Message::User{content,images} if typed_prompt(content)==FIRST&&images.is_empty())
                );
                let call = ToolCall::local(
                    ToolCallId::new("canonical-read").unwrap(),
                    ToolName::new("read_file").unwrap(),
                    r#"{"path":"proof.txt"}"#.to_owned(),
                );
                Ok(Box::pin(futures_util::stream::iter(vec![
                    Ok(StreamEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    }),
                    Ok(StreamEvent::ToolArguments {
                        id: call.id.clone(),
                        chunk: call.arguments_json.clone(),
                    }),
                    Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                        tool_calls: vec![call],
                        finish_reason: Some(FinishReason::ToolCalls),
                        ..ProviderCompletion::default()
                    }))),
                ])))
            }
            (ProviderMode::Create, 1) => {
                assert_eq!(messages.len(), 3);
                assert!(
                    matches!(messages[2],Message::ToolResult{tool_call_id,tool_name,content,status:ToolStatus::Success,..}
                    if tool_call_id.as_str()=="canonical-read"&&tool_name.as_str()=="read_file"&&content.contains(SENTINEL))
                );
                std::fs::write(&self.proof, format!("{messages:?}")).unwrap();
                Ok(text(FIRST_FINAL))
            }
            (ProviderMode::Continue, 0) => {
                assert_eq!(
                    messages.len(),
                    6,
                    "exact retained prefix, final answer, file evidence, and fresh user input"
                );
                let proof = std::fs::read_to_string(&self.proof).unwrap();
                assert_eq!(
                    format!("{:?}", &messages[..3]),
                    proof,
                    "fresh process must send the exact original typed user/call/result messages"
                );
                assert_eq!(
                    messages[4],
                    &Message::User {
                        content: "Session file evidence from previous tool execution. Re-read stale paths before relying on exact contents:\n- action=read status=success path=proof.txt model_view=full tool=read_file".to_owned(),
                        images: Vec::new(),
                    },
                    "retain the exact safety annotation also observed without persistence"
                );
                assert!(
                    matches!(messages[3],Message::Assistant{content:Some(content),tool_calls,..}
                    if content==FIRST_FINAL&&tool_calls.is_empty())
                );
                assert!(
                    matches!(messages[5],Message::User{content,images} if typed_prompt(content)==SECOND&&images.is_empty())
                );
                Ok(text(SECOND_FINAL))
            }
            _ => panic!("reopen/refusal cannot activate the provider or redispatch old work"),
        }
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        assert!(
            !matches!(self.mode, ProviderMode::Forbid),
            "side-effect-free reopen cannot query the provider"
        );
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

pub(crate) fn configured(
    workspace: &Path,
    state: &Path,
    provider: Arc<Provider>,
    durable: bool,
) -> System {
    let native = if durable {
        LocalHost::durable_read_only(workspace, state)
            .expect("SDK must admit an explicit canonical state root apart from tool workspace")
    } else {
        LocalHost::read_only(workspace).unwrap()
    };
    System::builder()
        .host(native.profile().unwrap())
        .model(ModelId::new("gpt-4").unwrap())
        .provider(provider)
        .build()
        .unwrap()
}

pub(crate) fn bounded<F: Future>(future: F) -> F::Output {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut future = Box::pin(future);
    loop {
        if let Poll::Ready(value) = future
            .as_mut()
            .poll(&mut Context::from_waker(noop_waker_ref()))
        {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "public SDK operation exceeded existing10second bound"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(crate) fn drive(
    session: &trogonai::Session,
    id: &str,
    prompt: &str,
    expected: &str,
) -> Vec<trogonai::EventEnvelope> {
    let mut run =
        bounded(session.start(Prompt::identified(RequestId::new(id).unwrap(), prompt))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut events = Vec::new();
    while let Some(event) = bounded(run.next()) {
        assert!(events.len() < 512 && Instant::now() < deadline);
        events.push(event.unwrap());
    }
    let outcome = bounded(run.finish()).unwrap();
    assert_eq!(outcome.outcome, TurnPresentationOutcome::Completed);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);
    assert_eq!(outcome.text, expected);
    events
}

pub(crate) fn refused(system: &System, id: &SessionId, expected: SessionReopenError) {
    match bounded(system.reopen(id)) {
        Err(Error::Reopen(actual)) => assert_eq!(actual, expected),
        Err(other) => panic!("reopen must preserve a typed native refusal: {other}"),
        Ok(_) => panic!("unsupported canonical state cannot open"),
    }
}

pub(crate) const QUEUED_INPUT: &str = "queued-read-one";
pub(crate) const QUEUED_TEXT: &str = "Read proof.txt once when an admitted worker runs this input.";

pub(crate) fn queued_case(case: &str, root: &Path, workspace: &Path, state: &Path, id: &SessionId) {
    let provider = Provider::new(ProviderMode::Forbid, root);
    let system = configured(workspace, state, provider.clone(), true);
    let descriptor = trogonai_native::LocalJournal::new(
        root.join("journal"),
        trogonai_native::JournalLimits::new(1024 * 1024, Duration::from_secs(2)).unwrap(),
    )
    .unwrap();
    let capability = bounded(descriptor.for_session(id)).unwrap();
    let canonical_before = metadata_witness(state);
    let workspace_before = metadata_witness(workspace);
    let queue = bounded(system.intake(id, capability))
        .expect("N10-07 durable intake binding must succeed after actual canonical SDK control");
    assert_eq!(queue.session_id(), id);
    assert_eq!(provider.calls(), 0);
    let input = trogonai::QueuedInputId::new(QUEUED_INPUT).unwrap();
    if case == "queued-lost-reply" {
        let acknowledgement = bounded(queue.enqueue(input.clone(), QUEUED_TEXT))
            .expect("identified native intake must acknowledge the durable input");
        assert_eq!(&acknowledgement.session, id);
        assert_eq!(acknowledgement.input, input);
        std::fs::write(
            root.join("queued-acknowledged.boundary"),
            b"ack-future-returned",
        )
        .unwrap();
    } else {
        let before = metadata_witness(&root.join("journal"));
        let observed = bounded(queue.reconnect()).unwrap();
        assert_eq!(observed.inputs().len(), 1);
        assert_eq!(observed.pending_inputs().count(), 1);
        assert_eq!(observed.pending_inputs().next().unwrap().input.id, input);
        assert!(observed.history().is_empty());
        assert!(observed.open_turn().is_none());
        assert_eq!(metadata_witness(&root.join("journal")), before);
        let acknowledgement = bounded(queue.enqueue(input.clone(), QUEUED_TEXT)).unwrap();
        assert_eq!(&acknowledgement.session, id);
        assert_eq!(acknowledgement.input, input);
        assert_eq!(metadata_witness(&root.join("journal")), before);
        assert!(matches!(
            bounded(queue.enqueue(input, "changed identified content")),
            Err(Error::Queue(trogonai::QueueError::InvalidInput))
        ));
        assert_eq!(metadata_witness(&root.join("journal")), before);
        let missing = SessionId::new("missing-queued-canonical").unwrap();
        let missing_capability = bounded(descriptor.for_session(&missing)).unwrap();
        assert!(matches!(
            bounded(system.intake(&missing, missing_capability)),
            Err(Error::Queue(trogonai::QueueError::InvalidState))
        ));
        let mismatched_capability = bounded(descriptor.for_session(id)).unwrap();
        assert!(matches!(
            bounded(system.intake(&missing, mismatched_capability)),
            Err(Error::Queue(trogonai::QueueError::BindingMismatch))
        ));
        let other_workspace = root.join("other-workspace");
        private_directory(&other_workspace);
        let wrong_workspace = configured(&other_workspace, state, provider.clone(), true);
        assert!(matches!(
            bounded(wrong_workspace.intake(id, bounded(descriptor.for_session(id)).unwrap())),
            Err(Error::Queue(trogonai::QueueError::BindingMismatch))
        ));
        let wrong_model = System::builder()
            .host(
                LocalHost::durable_read_only(workspace, state)
                    .unwrap()
                    .profile()
                    .unwrap(),
            )
            .model(ModelId::new("different-model").unwrap())
            .provider(provider.clone())
            .build()
            .unwrap();
        assert!(matches!(
            bounded(wrong_model.intake(id, bounded(descriptor.for_session(id)).unwrap())),
            Err(Error::Queue(trogonai::QueueError::BindingMismatch))
        ));
        let volatile = configured(workspace, state, provider.clone(), false);
        assert!(matches!(
            bounded(volatile.intake(id, bounded(descriptor.for_session(id)).unwrap())),
            Err(Error::Queue(trogonai::QueueError::InvalidState))
        ));
        assert_eq!(metadata_witness(&root.join("journal")), before);
    }
    assert_eq!(provider.calls(), 0);
    assert_eq!(metadata_witness(state), canonical_before);
    assert_eq!(metadata_witness(workspace), workspace_before);
    assert!(!workspace.join("proof.txt").exists());
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeWitness {
    pub(crate) directory: bool,
    pub(crate) bytes: Vec<u8>,
    pub(crate) readonly: bool,
    pub(crate) modified: std::time::SystemTime,
    #[cfg(unix)]
    pub(crate) identity: (u32, u32, u32, u64, u64, u64, i64, i64, i64, i64),
}

pub(crate) fn metadata_witness(root: &Path) -> BTreeMap<PathBuf, NodeWitness> {
    fn walk(
        root: &Path,
        path: &Path,
        bytes: &mut usize,
        result: &mut BTreeMap<PathBuf, NodeWitness>,
    ) {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        assert!(!metadata.file_type().is_symlink());
        assert!(metadata.is_dir() || metadata.is_file());
        let data = if metadata.is_file() {
            *bytes = bytes
                .checked_add(usize::try_from(metadata.len()).unwrap())
                .unwrap();
            assert!(
                *bytes <= 32 * 1024 * 1024,
                "retain existing total capture bound"
            );
            std::fs::read(path).unwrap()
        } else {
            Vec::new()
        };
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            (
                metadata.mode(),
                metadata.uid(),
                metadata.gid(),
                metadata.dev(),
                metadata.ino(),
                metadata.nlink(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        };
        result.insert(
            path.strip_prefix(root).unwrap().to_path_buf(),
            NodeWitness {
                directory: metadata.is_dir(),
                bytes: data,
                readonly: metadata.permissions().readonly(),
                modified: metadata.modified().unwrap(),
                #[cfg(unix)]
                identity,
            },
        );
        if metadata.is_dir() {
            for child in std::fs::read_dir(path).unwrap() {
                walk(root, &child.unwrap().path(), bytes, result);
            }
        }
    }
    let mut result = BTreeMap::new();
    walk(root, root, &mut 0, &mut result);
    result
}

pub(crate) fn native_journal_store(
    root: &Path,
) -> Arc<trogonai_harness_host_native::durable_journal::DurableJournalStore> {
    let directory = trogonai_harness_host_native::private_state::open_private_dir(root).unwrap();
    Arc::new(
        trogonai_harness_host_native::durable_journal::DurableJournalStore::new(
            trogonai_harness_host::PrivateStore::new(directory),
            Arc::new(trogonai_harness_host_native::SystemClock::new()),
            Arc::new(trogonai_harness_host_native::BlockingTimer),
            trogonai_harness_host::CancelToken::new(),
            trogonai_harness_host_native::durable_journal::DurableJournalLimits::new(
                1024 * 1024,
                Duration::from_secs(2),
            )
            .unwrap(),
        )
        .unwrap(),
    )
}

pub(crate) use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryTarget, Settlement,
    WorkerAdmissionId, WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus,
    WorkerClaim,
};
pub(crate) use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStore, JournalStoreError,
    LoadBounds,
};
pub(crate) use trogonai_harness_types::ContentHash;

pub(crate) struct ObservedNative {
    pub(crate) native: Arc<trogonai_harness_host_native::durable_journal::DurableJournalStore>,
    pub(crate) mutations: AtomicUsize,
    pub(crate) authority_calls: AtomicUsize,
}

impl ObservedNative {
    pub(crate) fn counts(&self) -> (usize, usize) {
        (
            self.mutations.load(Ordering::SeqCst),
            self.authority_calls.load(Ordering::SeqCst),
        )
    }
}

#[async_trait]
impl JournalStore for ObservedNative {
    async fn load(
        &self,
        id: &JournalId,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, JournalStoreError> {
        self.native.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.native.append(id, expected, event).await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.native.checkpoint(id, expected, snapshot).await
    }
    async fn put_blob(
        &self,
        id: &JournalId,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.native.put_blob(id, digest, bytes).await
    }
    async fn get_blob(
        &self,
        id: &JournalId,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.native.get_blob(id, digest).await
    }
    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.native
            .put_blob_at_epoch(id, epoch, digest, bytes)
            .await
    }
    async fn get_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.native.get_blob_at_epoch(id, epoch, digest).await
    }
}

#[async_trait]
impl HandoffStore for ObservedNative {
    async fn scope_status(
        &self,
        journal: &JournalId,
    ) -> Result<trogonai_harness_host::scope_lifecycle::ScopeStatus, HandoffError> {
        self.native.scope_status(journal).await
    }
    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.prepare_worker_admission(request).await
    }
    async fn admit_worker_admission(
        &self,
        admission: &WorkerAdmissionReceipt,
    ) -> Result<WorkerClaim, HandoffError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.admit_worker_admission(admission).await
    }
    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.native.worker_admission(journal, id).await
    }
    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.claim(request).await
    }
    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.claim_terminal(request).await
    }
    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.start(claim).await
    }
    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.check(claim)
    }
    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.check_journal(claim)
    }
    async fn confirm_claim(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
    ) -> Result<(), HandoffError> {
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.confirm_claim(claim, access).await
    }
    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.load_claimed(claim, access, bounds).await
    }
    async fn revoked(&self, claim: &WorkerClaim) {
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.revoked(claim).await
    }
    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.recovery_target(claim, proposed).await
    }
    async fn bound_recovery_target(
        &self,
        claim: &WorkerClaim,
    ) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.bound_recovery_target(claim).await
    }
    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.settle(claim, outcome).await
    }
    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.settlement(claim).await
    }
    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native.append_claimed(claim, expected, event).await
    }
    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        self.authority_calls.fetch_add(1, Ordering::SeqCst);
        self.native
            .checkpoint_claimed(claim, expected, snapshot)
            .await
    }
}

#[derive(Clone, Copy)]
pub(crate) enum SavedSpeed {
    Fast,
    Premium,
}

#[derive(Debug)]
pub(crate) struct ReopenPreferenceMigration;

#[async_trait]
impl trogonai_harness_session::migration::MigrationSettings for ReopenPreferenceMigration {
    async fn for_workspace(
        &self,
        _: &trogonai_harness_session::layout::WorkspaceRoot,
    ) -> trogonai_harness_session::durable_state::DurableSessionPreferences {
        trogonai_harness_session::durable_state::DurableSessionPreferences::new(
            ModelId::new("gpt-4").unwrap(),
        )
    }
}

pub(crate) fn canonical_fixture_store(
    fixture: &Fixture,
) -> trogonai_harness_session::native_embed::NativeEmbedSessionStore {
    use trogonai_harness_host::CancelToken;
    use trogonai_harness_host::private_state::PrivateStore;
    use trogonai_harness_host::trace::Tracer;
    use trogonai_harness_host_native::{BlockingTimer, SystemClock};
    use trogonai_harness_session::SessionStore;
    use trogonai_harness_session::layout::WorkspaceRoot;
    use trogonai_harness_session::log_markers::OpenMode;
    use trogonai_harness_session::native_embed::NativeEmbedSessionStore;
    use trogonai_harness_session::root::SessionsRoot;

    let directory =
        trogonai_harness_host_native::private_state::open_private_dir(&fixture.state()).unwrap();
    let root = SessionsRoot::over(
        PrivateStore::new(directory),
        fixture.state(),
        OpenMode::Writable,
    );
    let workspace = fixture.workspace();
    let workspace = WorkspaceRoot::new(workspace.to_str().unwrap()).unwrap();
    NativeEmbedSessionStore::new(
        SessionStore::new(root, workspace, Arc::new(ReopenPreferenceMigration)),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
        Arc::new(Tracer::disabled()),
    )
}

pub(crate) fn store_authentic_saved_speed(fixture: &Fixture, id: &SessionId, speed: SavedSpeed) {
    use trogonai_harness_session::durable_state::DecodeLimits;
    use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
    use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
    use trogonai_harness_types::service_tier::ServiceTierPreference;

    let store = canonical_fixture_store(fixture);
    let loaded = bounded(store.load_encoded(id)).unwrap().unwrap();
    assert!(loaded.value.len() <= MAX_SESSION_BYTES);
    let mut state = decode_state(
        std::str::from_utf8(&loaded.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(&state.id, id);
    assert!(state.recovery_checkpoint.is_none());
    assert!(!state.history.turns().is_empty());
    let workspace = fixture.workspace();
    assert_eq!(state.workspace_root.as_path(), workspace.as_path());
    state.preferences.fast_mode = matches!(speed, SavedSpeed::Fast);
    state.preferences.service_tier = match speed {
        SavedSpeed::Fast => ServiceTierPreference::Off,
        SavedSpeed::Premium => ServiceTierPreference::Ultrafast,
    };
    let expected_preferences = state.preferences.clone();
    let mut encoded = String::new();
    encode_state(&mut encoded, &state).unwrap();
    assert!(encoded.len() <= MAX_SESSION_BYTES);
    let revision = bounded(store.commit_encoded(encoded.as_bytes(), Some(&loaded.revision)))
        .expect("real canonical CAS writer admits a valid completed preference update");
    assert_ne!(revision, loaded.revision);
    let confirmed = bounded(store.load_encoded(id)).unwrap().unwrap();
    assert_eq!(confirmed.revision, revision);
    let confirmed_state = decode_state(
        std::str::from_utf8(&confirmed.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(confirmed_state.preferences, expected_preferences);
    assert_eq!(confirmed_state.history, state.history);
}

pub(crate) fn guard_bounds() -> LoadBounds {
    LoadBounds::new(1024 * 1024, 512).unwrap()
}

pub(crate) fn observed_native(fixture: &Fixture) -> Arc<ObservedNative> {
    let observed = Arc::new(ObservedNative {
        native: native_journal_store(&fixture.0.join("journal")),
        mutations: AtomicUsize::new(0),
        authority_calls: AtomicUsize::new(0),
    });
    let control = JournalId::new("intake-guard-native-control").unwrap();
    let before = bounded(observed.load(&control, guard_bounds())).unwrap();
    assert!(before.snapshot.is_none() && before.events.is_empty());
    assert_eq!(before.cursor.sequence.get(), 0);
    let inbox =
        trogonai_harness_acp::worker_handoff::WorkerInbox::new(observed.clone(), control.clone());
    let input = trogonai::QueuedInputId::new("intake-guard-positive-write").unwrap();
    assert_eq!(
        bounded(inbox.enqueue(input.clone(), "native observer positive control", &[])).unwrap(),
        input
    );
    assert_eq!(
        observed.counts(),
        (1, 0),
        "the adapter must observe the real native append"
    );
    let after = bounded(observed.native.load(&control, guard_bounds())).unwrap();
    assert_eq!(after.cursor.epoch, before.cursor.epoch);
    assert_eq!(
        after.cursor.sequence.get(),
        before.cursor.sequence.get() + 1
    );
    assert_eq!(after.events.len(), 1);
    let replayed = bounded(trogonai_harness_agent::portable_journal::Journal::open(
        observed.native.clone(),
        control,
    ))
    .unwrap();
    assert_eq!(replayed.state().pending_inputs().count(), 1);
    assert_eq!(
        replayed.state().pending_inputs().next().unwrap().input.id,
        input
    );
    assert!(replayed.state().history().is_empty() && replayed.state().open_turn().is_none());
    assert_eq!(
        bounded(inbox.enqueue(input.clone(), "native observer positive control", &[])).unwrap(),
        input
    );
    assert_eq!(
        observed.counts(),
        (1, 0),
        "a real exact retry is observational"
    );
    observed
}

pub(crate) fn admitted_cold_fixture() -> (Fixture, SessionId) {
    let fixture = Fixture::new();
    let id = fixture.create();
    child(
        &fixture,
        "reopen",
        Some(&id),
        &fixture.state(),
        &fixture.workspace(),
    );
    std::fs::remove_file(fixture.workspace().join("proof.txt")).unwrap();
    (fixture, id)
}

pub(crate) fn guard_roots(fixtures: &[&Fixture]) -> Vec<PathBuf> {
    fixtures
        .iter()
        .flat_map(|fixture| {
            [
                fixture.state(),
                fixture.workspace(),
                fixture.0.join("journal"),
            ]
        })
        .collect()
}

pub(crate) fn guard_canonical_state(
    fixture: &Fixture,
    id: &SessionId,
) -> trogonai_harness_session::durable_state::DurableSessionState {
    use trogonai_harness_session::durable_state::DecodeLimits;
    use trogonai_harness_session::durable_state_codec::decode_state;
    use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
    let loaded = bounded(canonical_fixture_store(fixture).load_encoded(id))
        .unwrap()
        .unwrap();
    assert!(loaded.value.len() <= MAX_SESSION_BYTES);
    let state = decode_state(
        std::str::from_utf8(&loaded.value).unwrap(),
        DecodeLimits {
            max_history_turns: MAX_SESSION_BYTES,
            max_value_bytes: MAX_SESSION_BYTES,
        },
    )
    .unwrap();
    assert_eq!(&state.id, id);
    assert!(state.recovery_checkpoint.is_none());
    assert!(!state.history.turns().is_empty());
    state
}

pub(crate) struct IntakeGuard<'a> {
    pub(crate) case: &'static str,
    pub(crate) fixture: &'a Fixture,
    pub(crate) system: System,
    pub(crate) provider: Arc<Provider>,
    pub(crate) id: &'a SessionId,
    pub(crate) journal: JournalId,
    pub(crate) observed: Arc<ObservedNative>,
    pub(crate) expected: trogonai::QueueError,
    pub(crate) roots: Vec<PathBuf>,
}

pub(crate) fn require_guard_refusal(guard: IntakeGuard<'_>) {
    let IntakeGuard {
        case,
        fixture,
        system,
        provider,
        id,
        journal,
        observed,
        expected,
        roots,
    } = guard;
    let native_before = bounded(observed.native.load(&journal, guard_bounds())).unwrap();
    let before: BTreeMap<_, _> = roots
        .iter()
        .map(|path| (path.clone(), metadata_witness(path)))
        .collect();
    let counts = observed.counts();
    assert_eq!(
        counts,
        (1, 0),
        "positive native control precedes the refusal case"
    );
    assert_eq!(provider.calls(), 0);
    assert!(!fixture.workspace().join("proof.txt").exists());
    let capability =
        trogonai::JournalCapability::admitted(id.clone(), journal.clone(), observed.clone());
    println!("SDK_INTAKE_GUARD_PREREQUISITES_VERIFIED={case}");
    let result = bounded(system.intake(id, capability));
    assert_eq!(
        observed.counts(),
        counts,
        "{case}: refusal must precede every native mutation or claim operation"
    );
    assert_eq!(
        provider.calls(),
        0,
        "{case}: refusal cannot invoke a provider"
    );
    assert_eq!(
        bounded(observed.native.load(&journal, guard_bounds())).unwrap(),
        native_before,
        "{case}: actual durable journal bytes/cursor cannot change"
    );
    for path in &roots {
        assert_eq!(
            metadata_witness(path),
            before[path],
            "{case}: all native bytes/metadata remain unchanged at {}",
            path.display()
        );
    }
    println!("SDK_INTAKE_GUARD_SIDE_EFFECT_WITNESSES_VERIFIED={case}");
    match result {
        Err(Error::Queue(actual)) => {
            assert_eq!(actual, expected, "{case}: exact typed intake refusal")
        }
        Err(other) => panic!(
            "SDK_INTAKE_GUARD_EXPECTED_TYPED_REFUSAL[{case}]: expected {expected:?}, got {other:?}"
        ),
        Ok(_) => {
            panic!("SDK_INTAKE_GUARD_EXPECTED_TYPED_REFUSAL[{case}]: invalid admission succeeded")
        }
    }
}

/// The owned child process body; each binary's `completed_session_child` runs it.
pub(crate) fn completed_session_child_main() {
    let case = std::env::var(CHILD_CASE).unwrap();
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).unwrap());
    let workspace = PathBuf::from(std::env::var_os(CHILD_WORKSPACE).unwrap());
    let state = PathBuf::from(std::env::var_os(CHILD_STATE).unwrap());
    assert!(root.is_absolute() && workspace.is_absolute() && state.is_absolute());
    assert!(
        workspace.starts_with(&root) && state.starts_with(&root) && !workspace.starts_with(&state)
    );
    let id = std::env::var(CHILD_ID)
        .ok()
        .map(|id| SessionId::new(id).unwrap());
    match case.as_str() {
        "create" | "volatile" => {
            let provider = Provider::new(ProviderMode::Create, &root);
            let system = configured(&workspace, &state, provider.clone(), case == "create");
            assert_eq!(provider.calls(), 0);
            let session = bounded(system.open()).unwrap();
            assert_eq!(provider.calls(), 0);
            let events = drive(&session, "completed-first-command", FIRST, FIRST_FINAL);
            assert_eq!(events.iter().filter(|event|matches!(&event.event,SessionEvent::ToolFinished{call_id,result:Some(result),..}
                if call_id.as_str()=="canonical-read"&&result.contains(SENTINEL))).count(),1);
            assert_eq!(provider.calls(), 2);
            println!("{CREATED}{}", session.id().as_str());
            if case == "volatile" {
                let id = session.id().clone();
                drop(session);
                let forbidden = Provider::new(ProviderMode::Forbid, &root);
                let fresh = configured(&workspace, &state, forbidden.clone(), false);
                assert!(matches!(
                    bounded(fresh.reopen(&id)),
                    Err(Error::NotImplemented(_))
                ));
                assert_eq!(forbidden.calls(), 0);
                assert!(snapshot(&state).is_empty());
            }
        }
        "reopen" | "continue" => {
            let provider = Provider::new(
                if case == "continue" {
                    ProviderMode::Continue
                } else {
                    ProviderMode::Forbid
                },
                &root,
            );
            let system = configured(&workspace, &state, provider.clone(), true);
            let session = bounded(system.reopen(id.as_ref().unwrap()))
                .expect("fresh facade loads completed canonical state");
            assert_eq!(session.id(), id.as_ref().unwrap());
            assert_eq!(provider.calls(), 0, "reopen must not start model/tool work");
            if case == "continue" {
                assert!(
                    !workspace.join("proof.txt").exists(),
                    "old tool source is deliberately absent"
                );
                let events = drive(&session, "fresh-second-command", SECOND, SECOND_FINAL);
                assert_eq!(provider.calls(), 1);
                assert!(!events.iter().any(|event| matches!(
                    event.event,
                    SessionEvent::ToolStarted { .. } | SessionEvent::ToolFinished { .. }
                )));
            }
        }
        "missing" | "invalid" | "workspace" => {
            let provider = Provider::new(ProviderMode::Forbid, &root);
            let system = configured(&workspace, &state, provider.clone(), true);
            let expected = match case.as_str() {
                "missing" => SessionReopenError::NotFound,
                "invalid" => SessionReopenError::InvalidState,
                _ => SessionReopenError::WorkspaceMismatch,
            };
            refused(&system, id.as_ref().unwrap(), expected);
            assert_eq!(provider.calls(), 0);
        }
        "queued-lost-reply" | "queued-reconnect-retry" => {
            queued_case(&case, &root, &workspace, &state, id.as_ref().unwrap());
        }
        _ => panic!("unknown owned child case"),
    }
    println!("{VERIFIED}");
}
