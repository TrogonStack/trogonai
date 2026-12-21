use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;

use trogonai_harness_contracts::tool::{
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::journal::{JournalStore, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolImage, ToolName};

const IMAGE_A: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
const IMAGE_B: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

fn image(data: &str) -> ToolImage {
    ToolImage {
        data: data.to_owned(),
        mime_type: "image/png".to_owned(),
    }
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("screenshot").unwrap(),
        "{}".to_owned(),
    )
}

struct Images {
    spec: ToolSpec,
    calls: AtomicUsize,
    store: Arc<MemoryJournalStore>,
    journal: JournalId,
}

#[async_trait(?Send)]
impl Tool for Images {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let durable = Journal::open(self.store.clone(), self.journal.clone()).await.unwrap();
        assert!(
            durable
                .state()
                .open_turn()
                .unwrap()
                .ambiguous_calls()
                .any(|call| call.id == context.call_id)
        );
        self.calls.fetch_add(1, Ordering::SeqCst);
        let payload = match context.call_id.as_str() {
            "original-image-a" => IMAGE_A,
            "newer-image-b" => IMAGE_B,
            "held-image-c" => return std::future::pending().await,
            _ => panic!("unexpected image tool redispatch"),
        };
        let mut outcome = ToolOutcome::text(format!("recorded {}", context.call_id.as_str()));
        outcome.images.push(image(payload));
        Ok(outcome)
    }
}

struct ImageModel {
    answers: Mutex<VecDeque<Vec<ToolCall>>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl ImageModel {
    fn new(answers: impl IntoIterator<Item = Vec<ToolCall>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            requests: Mutex::default(),
        })
    }
}

#[async_trait]
impl StreamProvider for ImageModel {
    fn host_binding(&self) -> Option<HostProviderBinding> {
        Some(admitted_a())
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let calls = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .expect("no duplicate image provider request");
        let mut events = Vec::new();
        for call in &calls {
            events.push(Ok(StreamEvent::ToolCallStarted {
                id: call.id.clone(),
                name: call.name.clone(),
            }));
            events.push(Ok(StreamEvent::ToolArguments {
                id: call.id.clone(),
                chunk: call.arguments_json.clone(),
            }));
        }
        if calls.is_empty() {
            events.push(Ok(StreamEvent::Content("images restored".to_owned())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: calls.is_empty().then(|| "images restored".to_owned()),
            finish_reason: Some(if calls.is_empty() {
                FinishReason::Stop
            } else {
                FinishReason::ToolCalls
            }),
            tool_calls: calls,
            ..ProviderCompletion::default()
        }))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("offline/r-model").unwrap()])
    }
}

fn runtime(model: Arc<ImageModel>, images: Arc<Images>) -> SessionRuntime<OfflineTransport> {
    let mut state = super::state(model, ProviderId::Gateway, "offline/r-model");
    {
        let cfg = Rc::get_mut(&mut state.cfg).unwrap();
        cfg.allow_native_tools = true;
        cfg.tool_registry = trogonai_harness_tooling::Registry::new().with(images).unwrap();
    }
    let catalog = trogonai_harness_gateway::catalog_json::parse_catalog(
        r#"{"data":[{"id":"offline/r-model","tags":["tool-use","vision"]}]}"#,
        trogonai_harness_gateway::CatalogView::Full,
    )
    .unwrap();
    state.connection.borrow_mut().capability_resolver.adopt(
        catalog,
        ProviderId::Gateway,
        trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
        state.host.clock.as_ref(),
    );
    block_on(SessionRuntime::open(
        state,
        Rc::new(WasmSessionBackend::new(Sessions::default())),
        Rc::new(AcpPromptHandler),
    ))
    .unwrap()
}

fn images_for<'a>(request: &'a ProviderRequest, id: &str) -> &'a [ToolImage] {
    let results = request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult {
                tool_call_id,
                tool_name,
                memory,
                ..
            } if tool_call_id.as_str() == id => {
                assert_eq!(tool_name.as_str(), "screenshot");
                Some(memory.as_ref().map_or(&[][..], |memory| memory.images()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1, "one provider result for the original stable call");
    results[0]
}

#[test]
fn progress_snapshot_reopen_delivers_each_original_tool_image_to_the_fresh_provider_without_redispatch() {
    assert_ne!(IMAGE_A, IMAGE_B);
    let journal = JournalId::new("distinct-image-progress-replay").unwrap();
    let store = Arc::new(MemoryJournalStore::default());
    let images = Arc::new(Images {
        spec: ToolSpec {
            name: ToolName::new("screenshot").unwrap(),
            description: "Capture the selected fixture image".to_owned(),
            input_schema: serde_json::json!({"type":"object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: PermissionTarget::default(),
            permission_category: None,
        },
        calls: AtomicUsize::new(0),
        store: store.clone(),
        journal: journal.clone(),
    });
    let original_model = ImageModel::new([
        vec![call("original-image-a")],
        vec![call("newer-image-b"), call("held-image-c")],
    ]);
    let original = runtime(original_model.clone(), images.clone());
    block_on(original.attach_journal(store.clone(), journal.clone())).unwrap();
    let (receipt, task) = block_on(original.prompt("image-turn", "Capture two distinct screenshots.", &[]));
    assert_eq!(receipt.request_id, "image-turn");
    assert_eq!(receipt.disposition, Disposition::Pending);
    assert_eq!(receipt.message, None);
    assert_eq!(original.result("image-turn"), receipt);
    let mut task = task.expect("the admitted pending prompt returns its turn task");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            task.as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                .is_pending()
        );
        if images.calls.load(Ordering::SeqCst) == 3 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "real image capture must reach the held third call"
        );
        std::thread::yield_now();
    }
    assert_eq!(original.result("image-turn"), receipt);
    {
        let requests = original_model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(images_for(&requests[1], "original-image-a"), &[image(IMAGE_A)]);
    }
    let before = block_on(original.journal_state()).unwrap();
    let open = before.open_turn().unwrap();
    assert_eq!(
        open.checkpoint().authority.credential_source,
        Some(CredentialSource::HostManaged)
    );
    assert_eq!(
        open.checkpoint().authority.credential_identity,
        Some(CredentialAuthority::derive_host_provider(admitted_a()))
    );
    assert_eq!(
        open.ambiguous_calls().map(|call| call.id.as_str()).collect::<Vec<_>>(),
        ["held-image-c"]
    );
    assert!(
        open.checkpoint()
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .any(|result| result.call.as_str() == "original-image-a")
    );
    let loaded = block_on(store.load(&journal, LoadBounds::new(1024 * 1024, 512).unwrap())).unwrap();
    assert!(
        loaded
            .events
            .iter()
            .filter(|event| { serde_json::from_slice::<serde_json::Value>(event).unwrap()["type"] == "turn_progress" })
            .count()
            >= 2,
        "production execution must persist progress after the original image"
    );
    block_on(original.snapshot_journal()).unwrap();
    let snapshotted = block_on(store.load(&journal, LoadBounds::new(1024 * 1024, 512).unwrap())).unwrap();
    assert!(snapshotted.snapshot.as_ref().is_some_and(|bytes| !bytes.is_empty()));
    assert!(snapshotted.events.is_empty());
    let durable = block_on(Journal::open(store.clone(), journal.clone())).unwrap();
    assert_eq!(durable.state().open_turn().unwrap().ambiguous_calls().count(), 1);
    drop(durable);
    drop(task);
    drop(original);
    println!("ACP_DISTINCT_IMAGE_REAL_PROGRESS_SNAPSHOT_AND_OWNER_DROP_VERIFIED");

    let fresh_model = ImageModel::new([Vec::new()]);
    let fresh = runtime(fresh_model.clone(), images.clone());
    block_on(fresh.attach_journal(store, journal)).unwrap();
    let (_, task) = block_on(fresh.resume("fresh-image-resume"));
    block_on(task.unwrap());
    assert_eq!(
        images.calls.load(Ordering::SeqCst),
        3,
        "recorded and ambiguous calls must not redispatch"
    );
    let requests = fresh_model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        images_for(&requests[0], "newer-image-b"),
        &[image(IMAGE_B)],
        "the newer image is a distinct positive control"
    );
    println!("ACP_DISTINCT_IMAGE_FRESH_PROVIDER_NEWER_B_AND_NO_REDISPATCH_VERIFIED");
    assert_eq!(
        images_for(&requests[0], "original-image-a"),
        &[image(IMAGE_A)],
        "ACP_DISTINCT_IMAGE_ORIGINAL_A_MUST_REACH_FRESH_PROVIDER"
    );
    assert_eq!(fresh.result("fresh-image-resume").disposition, Disposition::Accepted);
}
