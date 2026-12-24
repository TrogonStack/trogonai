#![allow(clippy::expect_used)]

//! How a tool's own output shape changes what the model is shown, and what the
//! session then believes the model saw.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_contracts::{
    AllowAll, FileRead, PermissionDecision, PermissionGate, PermissionMode, PermissionTarget, ReadCoverage,
    ReadTracker, Tool, ToolAdvertisement, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
    permission_denial_reason,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{DispatchOutcome, Dispatcher, ModelOutput, OutputLimit, OutputShape, Registry};
use trogonai_harness_types::{
    ContentHash, SessionId, ToolCall, ToolCallId, ToolName, ToolOutputFragment, ToolStructuredContent,
};

const BODY: &str = "a\nb\nc\nd\n";

/// A tool that shows a whole file it was built with.
struct Reader {
    spec: ToolSpec,
    body: String,
    fragments: Vec<ToolOutputFragment>,
}

impl Reader {
    fn shown(body: &str) -> Arc<dyn Tool> {
        Self::carrying(body, Vec::new())
    }

    fn carrying(body: &str, fragments: Vec<ToolOutputFragment>) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: ToolSpec {
                name: name(),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            body: body.to_owned(),
            fragments,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Reader {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(self.body.clone())
            .with_output_fragments(self.fragments.clone())
            .covering(ReadCoverage::FileShown)
            .reading(FileRead {
                path: std::path::PathBuf::from("/w/notes.txt"),
                modified: None,
                content_hash: ContentHash::of(self.body.as_bytes()),
            }))
    }
}

fn name() -> ToolName {
    ToolName::new("read_file").expect("static tool name")
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![std::path::PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn dispatched(registry: Registry, limit: OutputLimit) -> (DispatchOutcome, ReadTracker) {
    let tracker = Arc::new(Mutex::new(ReadTracker::new()));
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll))
        .with_limit(limit)
        .with_read_tracker(Arc::clone(&tracker));
    let call = ToolCall::local(ToolCallId::new("c1").expect("static call id"), name(), "{}".into());

    let outcome = futures_executor::block_on(dispatcher.dispatch(&call, &context()));
    assert!(outcome.is_success(), "the call itself succeeded");
    drop(dispatcher);

    let tracker = Mutex::into_inner(Arc::into_inner(tracker).expect("the dispatcher is gone"))
        .expect("nothing panicked while recording");
    (outcome, tracker)
}

fn recorded_coverage(tracker: &ReadTracker) -> ReadCoverage {
    tracker.lookup("/w/notes.txt").expect("the read was recorded").coverage
}

#[test]
fn a_tool_without_a_shape_is_shown_exactly_what_the_ceiling_allows() {
    let limit = OutputLimit { max_bytes: 256 };

    for body in [BODY.to_owned(), "line of output\n".repeat(64)] {
        let registry = Registry::new().with(Reader::shown(&body)).expect("registered");
        let (outcome, _) = dispatched(registry, limit);

        assert_eq!(
            outcome.content,
            ModelOutput::prepare(&name(), &body, limit).into_string(),
            "no shape leaves the bytes as they were"
        );
    }
}

#[test]
fn a_tool_with_a_shape_is_shown_the_shape_it_chose() {
    let registry = Registry::new()
        .with_shaped(Reader::shown(BODY), OutputShape::head(4))
        .expect("registered");

    let (outcome, _) = dispatched(registry, OutputLimit::default());

    assert_eq!(outcome.content, "a\nb\n[4 characters omitted; continue at line 3]");
    assert!(
        outcome.memory.was_truncated(),
        "the transcript no longer holds the whole result"
    );
}

#[test]
fn a_whole_file_read_the_shape_cut_no_longer_vouches_for_what_the_model_saw() {
    let registry = Registry::new()
        .with_shaped(Reader::shown(BODY), OutputShape::head(4))
        .expect("registered");

    let (outcome, tracker) = dispatched(registry, OutputLimit::default());

    assert_eq!(outcome.memory.coverage(), Some(ReadCoverage::FileHashed));
    assert_eq!(recorded_coverage(&tracker), ReadCoverage::FileHashed);
    assert!(
        !recorded_coverage(&tracker).covers_model_view(),
        "an overwrite must not trust a view the model never saw in full"
    );
    assert!(
        recorded_coverage(&tracker).covers_file(),
        "the shape cut the view, not the digest, which still describes the whole file"
    );
}

#[test]
fn a_whole_file_read_the_shape_left_alone_still_vouches_for_it() {
    let registry = Registry::new()
        .with_shaped(Reader::shown("a\nb\n"), OutputShape::tail(2, 4))
        .expect("registered");

    let (outcome, tracker) = dispatched(registry, OutputLimit::default());

    assert_eq!(outcome.content, "a\nb\n");
    assert_eq!(outcome.memory.coverage(), Some(ReadCoverage::FileShown));
    assert_eq!(recorded_coverage(&tracker), ReadCoverage::FileShown);
}

#[test]
fn a_tail_shape_does_not_leave_a_whole_file_read_claiming_the_whole_file() {
    let registry = Registry::new()
        .with_shaped(Reader::shown(BODY), OutputShape::tail(2, 1_024))
        .expect("registered");

    let (outcome, tracker) = dispatched(registry, OutputLimit::default());

    assert_eq!(outcome.content, "[2 lines and 4 bytes omitted]\nc\nd\n");
    assert_eq!(outcome.memory.coverage(), Some(ReadCoverage::FileHashed));
    assert_eq!(recorded_coverage(&tracker), ReadCoverage::FileHashed);
    assert!(!recorded_coverage(&tracker).covers_model_view());
}

#[test]
fn a_shape_travels_with_its_tool_and_leaves_with_it() {
    let shape = OutputShape::head(4);
    let mut registry = Registry::new();
    registry
        .register_shaped(Reader::shown(BODY), shape)
        .expect("registered");
    assert_eq!(registry.output_shape(&name()), Some(shape));

    assert!(registry.remove(&name()).is_some());
    assert!(registry.output_shape(&name()).is_none());

    registry.register(Reader::shown(BODY)).expect("registered again");
    assert!(
        registry.output_shape(&name()).is_none(),
        "a tool registered without a shape does not inherit the last one"
    );
}

#[test]
fn a_shape_sees_the_end_a_result_budget_would_have_dropped() {
    let body = format!("{}\nFINAL\n", "x".repeat(2_048));
    let fragment = ToolOutputFragment::Json(ToolStructuredContent::parse(r#"{"ok":true}"#).expect("json"));
    let registry = Registry::new()
        .with_shaped(Reader::carrying(&body, vec![fragment]), OutputShape::tail(1, 128))
        .expect("registered");

    let (outcome, _) = dispatched(registry, OutputLimit { max_bytes: 1_024 });

    assert!(
        outcome.content.ends_with("FINAL\n"),
        "the tail the tool chose survives: {}",
        outcome.content
    );
    assert!(!outcome.content.contains("structured content omitted"));
    assert_eq!(outcome.output_fragments.len(), 1, "the shaped text left room for it");
}

/// A gate that refuses every call.
struct Refusing;

impl ToolAdvertisement for Refusing {}

#[async_trait]
impl PermissionGate for Refusing {
    async fn evaluate(
        &self,
        _spec: &ToolSpec,
        _requires_approval: bool,
        _arguments: &serde_json::Value,
        _context: &ToolContext,
    ) -> PermissionDecision {
        PermissionDecision::policy_denied("not here")
    }
}

#[test]
fn a_refusal_keeps_its_structure_whatever_shape_the_tool_chose() {
    let registry = Registry::new()
        .with_shaped(Reader::shown(BODY), OutputShape::head(4))
        .expect("registered");
    let dispatcher = Dispatcher::new(registry, Arc::new(Refusing));
    let call = ToolCall::local(ToolCallId::new("c1").expect("static call id"), name(), "{}".into());

    let outcome = futures_executor::block_on(dispatcher.dispatch(&call, &context()));

    assert!(!outcome.is_success());
    assert!(
        permission_denial_reason(&outcome.content).is_some(),
        "denial recovery still reads the refusal: {}",
        outcome.content
    );
}
