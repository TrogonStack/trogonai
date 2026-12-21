#![allow(clippy::expect_used, clippy::panic)]
use std::future::{Future, poll_fn};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_contracts::{AllowAll, Tool, ToolContext, ToolError, ToolObservations};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_mcp::runtime::{
    Access, DynamicToolCatalog, RuntimeError, SchemaPayload, SearchResult, ToolSchemaResult,
};
use trogonai_harness_tooling::mcp_dispatch_args::selected_tool_message;
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_tools::mcp_meta::{McpSearchToolsTool, McpSelectToolTool};
use trogonai_harness_types::{ContentHash, McpToolBinding, SessionId, ToolCall, ToolCallId, ToolStatus};

const NAME: &str = "mcp_docs_lookup";
const SCHEMA: &str = r#"{"type":"object","properties":{"query":{"type":"string"}}}"#;
const NOTICE: &str = "catalogue notice";

#[derive(Clone, Copy)]
#[allow(dead_code, reason = "Each integration target uses one catalogue operation.")]
pub enum Operation {
    Search,
    Select,
}

impl Operation {
    fn arguments(self) -> Value {
        match self {
            Self::Search => json!({"query":"docs lookup", "limit":3}),
            Self::Select => json!({"name":NAME}),
        }
    }

    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "Registry requires Arc handles for single-threaded tools."
    )]
    fn tool(self, catalog: Arc<Catalogue>) -> Arc<dyn Tool> {
        match self {
            Self::Search => Arc::new(McpSearchToolsTool::new().searching(catalog)),
            Self::Select => Arc::new(McpSelectToolTool::new().selecting(catalog)),
        }
    }

    fn assert_response(self, content: &str, observations: Option<&ToolObservations>) {
        let observations = observations.expect("catalogue notice");
        assert_eq!(observations.context_notices, [NOTICE]);
        match self {
            Self::Search => {
                assert_eq!(content, "one matching tool");
                assert!(observations.selected_dynamic_tool.is_none());
            }
            Self::Select => {
                assert_eq!(content, selected_tool_message(NAME));
                let selected = observations.selected_dynamic_tool.as_ref().expect("selection");
                assert_eq!(selected.name.as_str(), NAME);
                assert_eq!(selected.schema_json, SCHEMA);
                assert_eq!(selected.binding, Some(binding()));
            }
        }
    }
}

fn binding() -> McpToolBinding {
    McpToolBinding {
        runtime_generation: 7,
        connection_generation: 2,
        catalog_generation: 3,
        auth_generation: 4,
        authority_id: 5,
        definition_digest: ContentHash::of(SCHEMA.as_bytes()),
    }
}

#[derive(Default)]
struct Catalogue {
    calls: AtomicUsize,
    releases: AtomicUsize,
    ready: AtomicBool,
    reply_waker: Mutex<Option<Waker>>,
}

struct ReadLease<'a>(&'a Catalogue);

impl Drop for ReadLease<'_> {
    fn drop(&mut self) {
        self.0.releases.fetch_add(1, Ordering::SeqCst);
    }
}

impl Catalogue {
    async fn read(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _lease = ReadLease(self);
        poll_fn(|task| {
            let mut waker = self.reply_waker.lock().expect("reply waker");
            if self.ready.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                *waker = Some(task.waker().clone());
                Poll::Pending
            }
        })
        .await;
    }

    fn reply(&self) {
        self.ready.store(true, Ordering::SeqCst);
        if let Some(waker) = self.reply_waker.lock().expect("reply waker").take() {
            waker.wake();
        }
    }

    fn assert_counts(&self, calls: usize, releases: usize) {
        assert_eq!(self.calls.load(Ordering::SeqCst), calls);
        assert_eq!(self.releases.load(Ordering::SeqCst), releases);
    }
}

#[async_trait(?Send)]
impl DynamicToolCatalog for Catalogue {
    fn read_cancellation(&self) -> trogonai_harness_mcp::runtime::CatalogReadCancellation {
        trogonai_harness_mcp::runtime::CatalogReadCancellation::DropSafe
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        access: Access<'_>,
        _cancel: Option<&CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        assert_eq!(query, "docs lookup");
        assert_eq!(limit, 3);
        assert!(matches!(access, Access::Unrestricted));
        self.read().await;
        Ok(SearchResult {
            model_output: "one matching tool".to_owned(),
            notice: Some(NOTICE.to_owned()),
            selected_tools: Vec::new(),
        })
    }

    async fn schema_for(
        &self,
        name: &str,
        access: Access<'_>,
        _cancel: Option<&CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        assert_eq!(name, NAME);
        assert!(matches!(access, Access::Unrestricted));
        self.read().await;
        Ok(Some(ToolSchemaResult::Selected(SchemaPayload {
            model_output: SCHEMA.to_owned(),
            notice: Some(NOTICE.to_owned()),
            binding: Some(binding()),
        })))
    }
}

#[derive(Default)]
struct Wakes(AtomicUsize);

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn context(call_id: &str) -> ToolContext {
    ToolContext {
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("catalogue-session").expect("session"),
        call_id: ToolCallId::new(call_id).expect("call"),
        mode: trogonai_harness_contracts::PermissionMode::Ask,
        workspace_roots: Vec::new(),
        home: None,
        tool_result_store: None,
        cancel: CancelToken::new(),
        trace_parent: None,
    }
}

fn dispatcher(tool: Arc<dyn Tool>) -> Dispatcher {
    Dispatcher::new(
        Registry::new().with(tool).expect("registered metatool"),
        Arc::new(AllowAll),
    )
}

fn call(tool: &dyn Tool, operation: Operation, context: &ToolContext) -> ToolCall {
    ToolCall::local(
        context.call_id.clone(),
        tool.spec().name.clone(),
        operation.arguments().to_string(),
    )
}

pub fn started_tool_cancellation(operation: Operation) {
    let catalog = Arc::new(Catalogue::default());
    let tool = operation.tool(Arc::clone(&catalog));
    let context = context("initial");
    let mut read = Box::pin(tool.call(operation.arguments(), &context));
    let wakes = Arc::new(Wakes::default());
    let waker = Waker::from(Arc::clone(&wakes));
    let mut task = Context::from_waker(&waker);
    assert!(read.as_mut().poll(&mut task).is_pending());
    catalog.assert_counts(1, 0);

    context.cancel.cancel();

    assert!(wakes.0.load(Ordering::SeqCst) > 0, "cancellation must wake the tool");
    assert!(matches!(
        read.as_mut().poll(&mut task),
        Poll::Ready(Err(ToolError::Cancelled))
    ));
    catalog.assert_counts(1, 1);
    assert!(!catalog.ready.load(Ordering::SeqCst), "the owner never replied");
}

pub fn started_dispatch_cancellation(operation: Operation) {
    let catalog = Arc::new(Catalogue::default());
    let tool = operation.tool(Arc::clone(&catalog));
    let dispatcher = dispatcher(Arc::clone(&tool));
    let initial = context("initial");
    let call = call(&*tool, operation, &initial);
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &initial));
    let waker = Waker::noop();
    let mut task = Context::from_waker(waker);
    assert!(dispatch.as_mut().poll(&mut task).is_pending());
    catalog.assert_counts(1, 0);

    initial.cancel.cancel();

    let Poll::Ready(result) = dispatch.as_mut().poll(&mut task) else {
        panic!("a cancelled catalogue read must settle without an owner response");
    };
    assert_eq!(result.status, ToolStatus::Cancelled);
    assert!(result.observations.is_none());
    catalog.assert_counts(1, 1);
    assert!(!catalog.ready.load(Ordering::SeqCst));

    catalog.reply();
    let retry = context("retry");
    assert_eq!(initial.session_id, retry.session_id);
    let retry_call = ToolCall::local(retry.call_id.clone(), call.name.clone(), call.arguments_json.clone());
    let result = block_on(dispatcher.dispatch(&retry_call, &retry));
    assert_eq!(result.status, ToolStatus::Success);
    operation.assert_response(&result.content, result.observations.as_deref());
    catalog.assert_counts(2, 2);
}

pub fn precancelled_tool(operation: Operation) {
    let catalog = Arc::new(Catalogue::default());
    let tool = operation.tool(Arc::clone(&catalog));
    let context = context("precancelled");
    context.cancel.cancel();
    let mut read = Box::pin(tool.call(operation.arguments(), &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(matches!(
        read.as_mut().poll(&mut task),
        Poll::Ready(Err(ToolError::Cancelled))
    ));
    catalog.assert_counts(0, 0);
}

pub fn precancelled_dispatch(operation: Operation) {
    let catalog = Arc::new(Catalogue::default());
    let tool = operation.tool(Arc::clone(&catalog));
    let dispatcher = dispatcher(Arc::clone(&tool));
    let context = context("precancelled");
    context.cancel.cancel();
    let result = block_on(dispatcher.dispatch(&call(&*tool, operation, &context), &context));
    assert_eq!(result.status, ToolStatus::Cancelled);
    catalog.assert_counts(0, 0);
}

pub fn ordinary_tool_response(operation: Operation) {
    let catalog = Arc::new(Catalogue::default());
    let tool = operation.tool(Arc::clone(&catalog));
    let context = context("normal");
    let mut read = Box::pin(tool.call(operation.arguments(), &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(read.as_mut().poll(&mut task).is_pending());
    catalog.assert_counts(1, 0);
    catalog.reply();
    let Poll::Ready(Ok(outcome)) = read.as_mut().poll(&mut task) else {
        panic!("an ordinary catalogue answer must finish the read");
    };
    assert!(!outcome.is_error);
    operation.assert_response(&outcome.content, outcome.observations.as_deref());
    catalog.assert_counts(1, 1);
}

pub fn ordinary_dispatch_response(operation: Operation) {
    let catalog = Arc::new(Catalogue::default());
    let tool = operation.tool(Arc::clone(&catalog));
    let dispatcher = dispatcher(Arc::clone(&tool));
    let context = context("normal");
    let call = call(&*tool, operation, &context);
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(dispatch.as_mut().poll(&mut task).is_pending());
    catalog.assert_counts(1, 0);
    catalog.reply();
    let Poll::Ready(result) = dispatch.as_mut().poll(&mut task) else {
        panic!("an ordinary catalogue answer must settle dispatch");
    };
    assert_eq!(result.status, ToolStatus::Success);
    operation.assert_response(&result.content, result.observations.as_deref());
    catalog.assert_counts(1, 1);
}

pub fn simultaneous_ready_tool_cancellation(operation: Operation) {
    let catalog = Arc::new(Catalogue::default());
    let tool = operation.tool(Arc::clone(&catalog));
    let context = context("simultaneous");
    let mut read = Box::pin(tool.call(operation.arguments(), &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(read.as_mut().poll(&mut task).is_pending());
    catalog.assert_counts(1, 0);
    catalog.reply();
    context.cancel.cancel();
    assert!(matches!(
        read.as_mut().poll(&mut task),
        Poll::Ready(Err(ToolError::Cancelled))
    ));
    catalog.assert_counts(1, 1);
    assert!(catalog.ready.load(Ordering::SeqCst));
}

pub fn simultaneous_ready_dispatch_cancellation(operation: Operation) {
    let catalog = Arc::new(Catalogue::default());
    let tool = operation.tool(Arc::clone(&catalog));
    let dispatcher = dispatcher(Arc::clone(&tool));
    let context = context("simultaneous");
    let call = call(&*tool, operation, &context);
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(dispatch.as_mut().poll(&mut task).is_pending());
    catalog.assert_counts(1, 0);
    catalog.reply();
    context.cancel.cancel();
    let Poll::Ready(result) = dispatch.as_mut().poll(&mut task) else {
        panic!("simultaneous cancellation and response must settle");
    };
    assert_eq!(result.status, ToolStatus::Cancelled);
    assert!(result.observations.is_none());
    catalog.assert_counts(1, 1);
    assert!(catalog.ready.load(Ordering::SeqCst));
}

const DEFAULT_ERROR: &str = "McpDefaultReadFailed";
const DEFAULT_REFUSAL: &str = "that tool is disabled";

#[derive(Clone, Copy, Debug)]
#[allow(dead_code, reason = "Search has no typed reported-refusal response.")]
pub enum DefaultReply {
    Success,
    Error,
    ReportedRefusal,
}

#[derive(Clone, Copy, Debug)]
pub enum DefaultOrdering {
    CancelWhilePending,
    ReplyThenCancel,
    CancelThenReply,
    CancelDuringReply,
}

struct SettlingCatalogue {
    reply: DefaultReply,
    cancel_during_reply: Option<CancelToken>,
    calls: AtomicUsize,
    releases: AtomicUsize,
    completed: AtomicUsize,
    ready: AtomicBool,
    reply_waker: Mutex<Option<Waker>>,
}

struct SettlingReadLease<'a>(&'a SettlingCatalogue);

impl Drop for SettlingReadLease<'_> {
    fn drop(&mut self) {
        self.0.releases.fetch_add(1, Ordering::SeqCst);
    }
}

impl SettlingCatalogue {
    fn new(reply: DefaultReply, cancel_during_reply: Option<CancelToken>) -> Self {
        Self {
            reply,
            cancel_during_reply,
            calls: AtomicUsize::new(0),
            releases: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            ready: AtomicBool::new(false),
            reply_waker: Mutex::new(None),
        }
    }

    async fn read(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _lease = SettlingReadLease(self);
        poll_fn(|task| {
            let mut waker = self.reply_waker.lock().expect("default reply waker");
            if self.ready.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                *waker = Some(task.waker().clone());
                Poll::Pending
            }
        })
        .await;
        if let Some(cancel) = &self.cancel_during_reply {
            cancel.cancel();
        }
    }

    fn reply(&self) {
        self.ready.store(true, Ordering::SeqCst);
        if let Some(waker) = self.reply_waker.lock().expect("default reply waker").take() {
            waker.wake();
        }
    }

    fn assert_counts(&self, calls: usize, releases: usize, completed: usize) {
        assert_eq!(self.calls.load(Ordering::SeqCst), calls, "default read entries");
        assert_eq!(
            self.releases.load(Ordering::SeqCst),
            releases,
            "default read lease drops"
        );
        assert_eq!(
            self.completed.load(Ordering::SeqCst),
            completed,
            "actual catalogue responses"
        );
    }
}

#[async_trait(?Send)]
impl DynamicToolCatalog for SettlingCatalogue {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        access: Access<'_>,
        cancel: Option<&CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        assert_eq!(query, "docs lookup");
        assert_eq!(limit, 3);
        assert!(matches!(access, Access::Unrestricted));
        assert!(cancel.is_none());
        self.read().await;
        let answer = match self.reply {
            DefaultReply::Success => Ok(SearchResult {
                model_output: "one matching tool".to_owned(),
                notice: Some(NOTICE.to_owned()),
                selected_tools: Vec::new(),
            }),
            DefaultReply::Error => Err(RuntimeError::failed(DEFAULT_ERROR)),
            DefaultReply::ReportedRefusal => {
                panic!("SearchResult cannot encode a reported refusal")
            }
        };
        self.completed.fetch_add(1, Ordering::SeqCst);
        answer
    }

    async fn schema_for(
        &self,
        name: &str,
        access: Access<'_>,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        assert_eq!(name, NAME);
        assert!(matches!(access, Access::Unrestricted));
        assert!(cancel.is_none());
        self.read().await;
        let answer = match self.reply {
            DefaultReply::Success => Ok(Some(ToolSchemaResult::Selected(SchemaPayload {
                model_output: SCHEMA.to_owned(),
                notice: Some(NOTICE.to_owned()),
                binding: Some(binding()),
            }))),
            DefaultReply::Error => Err(RuntimeError::failed(DEFAULT_ERROR)),
            DefaultReply::ReportedRefusal => Ok(Some(ToolSchemaResult::Rejected(SchemaPayload {
                model_output: DEFAULT_REFUSAL.to_owned(),
                notice: Some(NOTICE.to_owned()),
                binding: None,
            }))),
        };
        self.completed.fetch_add(1, Ordering::SeqCst);
        answer
    }
}

impl Operation {
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "Registry requires Arc handles for single-threaded tools."
    )]
    fn settling_tool(self, catalog: Arc<SettlingCatalogue>) -> Arc<dyn Tool> {
        assert_eq!(
            catalog.read_cancellation(),
            trogonai_harness_mcp::runtime::CatalogReadCancellation::SettleStarted,
        );
        match self {
            Self::Search => Arc::new(McpSearchToolsTool::new().searching(catalog)),
            Self::Select => Arc::new(McpSelectToolTool::new().selecting(catalog)),
        }
    }

    fn default_error(self) -> String {
        let name = match self {
            Self::Search => "mcp_search_tools",
            Self::Select => "mcp_select_tool",
        };
        trogonai_harness_contracts::ExecutionFailure::from_error_name(
            trogonai_harness_types::ToolName::new(name).expect("metatool name"),
            DEFAULT_ERROR,
        )
        .to_json()
    }
}

fn assert_refusal_observations(observations: &ToolObservations) {
    assert_eq!(
        observations,
        &ToolObservations {
            context_notices: vec![NOTICE.to_owned()],
            ..ToolObservations::default()
        },
    );
}

pub fn default_tool_response(operation: Operation, reply: DefaultReply) {
    let catalog = Arc::new(SettlingCatalogue::new(reply, None));
    let tool = operation.settling_tool(Arc::clone(&catalog));
    let context = context("default-normal");
    let mut read = Box::pin(tool.call(operation.arguments(), &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(read.as_mut().poll(&mut task).is_pending());
    catalog.assert_counts(1, 0, 0);
    catalog.reply();
    let Poll::Ready(result) = read.as_mut().poll(&mut task) else {
        panic!("a released default read must finish");
    };
    match (reply, result) {
        (DefaultReply::Success, Ok(outcome)) => {
            assert!(!outcome.is_error);
            operation.assert_response(&outcome.content, outcome.observations.as_deref());
        }
        (DefaultReply::Error, Err(ToolError::Failed(message))) => {
            assert_eq!(message, operation.default_error());
        }
        (DefaultReply::ReportedRefusal, Err(ToolError::Reported { message, observations })) => {
            assert_eq!(message, DEFAULT_REFUSAL);
            assert_refusal_observations(&observations);
        }
        (reply, result) => panic!("wrong default response for {reply:?}: {result:?}"),
    }
    catalog.assert_counts(1, 1, 1);
    assert!(!context.cancel.is_cancelled());
    std::hint::black_box(&read);
    drop(read);
    catalog.assert_counts(1, 1, 1);
}

pub fn default_dispatch_response(operation: Operation, reply: DefaultReply) {
    let catalog = Arc::new(SettlingCatalogue::new(reply, None));
    let tool = operation.settling_tool(Arc::clone(&catalog));
    let dispatcher = dispatcher(Arc::clone(&tool));
    let context = context("default-normal");
    let call = call(&*tool, operation, &context);
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let mut task = Context::from_waker(Waker::noop());
    assert!(dispatch.as_mut().poll(&mut task).is_pending());
    catalog.assert_counts(1, 0, 0);
    catalog.reply();
    let Poll::Ready(result) = dispatch.as_mut().poll(&mut task) else {
        panic!("a released default read must settle dispatch");
    };
    match reply {
        DefaultReply::Success => {
            assert_eq!(result.status, ToolStatus::Success);
            operation.assert_response(&result.content, result.observations.as_deref());
        }
        DefaultReply::Error => {
            assert_eq!(result.status, ToolStatus::Error);
            assert_eq!(result.content, operation.default_error());
            assert!(result.observations.is_none());
        }
        DefaultReply::ReportedRefusal => {
            assert_eq!(result.status, ToolStatus::Error);
            assert_eq!(result.content, DEFAULT_REFUSAL);
            assert_refusal_observations(result.observations.as_deref().expect("refusal notice"));
        }
    }
    catalog.assert_counts(1, 1, 1);
    assert!(!context.cancel.is_cancelled());
    std::hint::black_box(&dispatch);
    drop(dispatch);
    catalog.assert_counts(1, 1, 1);
}

fn cancelled_default_response<T>(
    catalog: &SettlingCatalogue,
    context: &ToolContext,
    ordering: DefaultOrdering,
    wakes: &Wakes,
    mut poll: impl FnMut() -> Poll<T>,
) -> T {
    catalog.assert_counts(1, 0, 0);
    assert!(!catalog.ready.load(Ordering::SeqCst));
    assert!(!context.cancel.is_cancelled());
    let before = wakes.0.load(Ordering::SeqCst);
    match ordering {
        DefaultOrdering::CancelWhilePending => {
            context.cancel.cancel();
            assert!(wakes.0.load(Ordering::SeqCst) > before);
            for _ in 0..2 {
                assert!(poll().is_pending(), "DEFAULT_READ_ABANDONED_BEFORE_SETTLEMENT");
                catalog.assert_counts(1, 0, 0);
                assert!(!catalog.ready.load(Ordering::SeqCst));
            }
            let before_reply = wakes.0.load(Ordering::SeqCst);
            catalog.reply();
            assert!(wakes.0.load(Ordering::SeqCst) > before_reply);
        }
        DefaultOrdering::ReplyThenCancel => {
            catalog.reply();
            context.cancel.cancel();
        }
        DefaultOrdering::CancelThenReply => {
            context.cancel.cancel();
            catalog.reply();
        }
        DefaultOrdering::CancelDuringReply => {
            catalog.reply();
            assert!(!context.cancel.is_cancelled());
        }
    }
    assert!(catalog.ready.load(Ordering::SeqCst));
    catalog.assert_counts(1, 0, 0);
    let Poll::Ready(result) = poll() else {
        panic!("a default read must finish once the owner actually settles: {ordering:?}");
    };
    assert!(context.cancel.is_cancelled());
    catalog.assert_counts(1, 1, 1);
    result
}

pub fn default_tool_cancellation(operation: Operation, reply: DefaultReply, ordering: DefaultOrdering) {
    let context = context("default-cancelled");
    let cancel_during_reply = matches!(ordering, DefaultOrdering::CancelDuringReply).then(|| context.cancel.clone());
    let catalog = Arc::new(SettlingCatalogue::new(reply, cancel_during_reply));
    let tool = operation.settling_tool(Arc::clone(&catalog));
    let mut read = Box::pin(tool.call(operation.arguments(), &context));
    let wakes = Arc::new(Wakes::default());
    let waker = Waker::from(Arc::clone(&wakes));
    let mut task = Context::from_waker(&waker);
    assert!(read.as_mut().poll(&mut task).is_pending());
    let result = cancelled_default_response(&catalog, &context, ordering, &wakes, || read.as_mut().poll(&mut task));
    assert!(
        matches!(result, Err(ToolError::Cancelled)),
        "DEFAULT_TOOL_LEAKED_RESPONSE: {result:?}"
    );
    catalog.assert_counts(1, 1, 1);
    std::hint::black_box(&read);
    drop(read);
    catalog.assert_counts(1, 1, 1);
}

pub fn default_dispatch_cancellation(operation: Operation, reply: DefaultReply, ordering: DefaultOrdering) {
    let context = context("default-cancelled");
    let cancel_during_reply = matches!(ordering, DefaultOrdering::CancelDuringReply).then(|| context.cancel.clone());
    let catalog = Arc::new(SettlingCatalogue::new(reply, cancel_during_reply));
    let tool = operation.settling_tool(Arc::clone(&catalog));
    let dispatcher = dispatcher(Arc::clone(&tool));
    let call = call(&*tool, operation, &context);
    let mut dispatch = Box::pin(dispatcher.dispatch(&call, &context));
    let wakes = Arc::new(Wakes::default());
    let waker = Waker::from(Arc::clone(&wakes));
    let mut task = Context::from_waker(&waker);
    assert!(dispatch.as_mut().poll(&mut task).is_pending());
    let result = cancelled_default_response(&catalog, &context, ordering, &wakes, || {
        dispatch.as_mut().poll(&mut task)
    });
    assert_eq!(
        result.status,
        ToolStatus::Cancelled,
        "DEFAULT_DISPATCH_LEAKED_RESPONSE: {result:?}"
    );
    assert_eq!(result.content, "cancelled");
    assert!(result.observations.is_none());
    assert!(result.durable_text.is_none());
    assert!(result.images.is_empty());
    assert!(result.output_fragments.is_empty());
    assert!(result.touched_paths.is_empty());
    assert!(result.status_detail.is_none());
    catalog.assert_counts(1, 1, 1);
    std::hint::black_box(&dispatch);
    drop(dispatch);
    catalog.assert_counts(1, 1, 1);
}
