#![allow(clippy::expect_used)]

//! What the session remembers about the files a call read.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_contracts::{
    AllowAll, FileRead, PermissionMode, PermissionTarget, ReadCoverage, ReadTracker, Tool, ToolContext, ToolError,
    ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{ContentHash, SessionId, ToolCall, ToolCallId, ToolName};

/// A tool that reports the read it was built with.
struct Reader {
    spec: ToolSpec,
    read: Option<FileRead>,
    coverage: Option<ReadCoverage>,
}

impl Reader {
    fn registered(read: Option<FileRead>, coverage: Option<ReadCoverage>) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new("read_file").expect("static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            read,
            coverage,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Reader {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let mut outcome = ToolOutcome::text("1: line\n");
        if let Some(coverage) = self.coverage {
            outcome = outcome.covering(coverage);
        }
        if let Some(read) = self.read.clone() {
            outcome = outcome.reading(read);
        }
        Ok(outcome)
    }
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

fn observation() -> FileRead {
    FileRead {
        path: std::path::PathBuf::from("/w/notes.txt"),
        modified: None,
        content_hash: ContentHash::of(b"body\n"),
    }
}

fn tracked(read: Option<FileRead>, coverage: Option<ReadCoverage>) -> ReadTracker {
    let registry = Registry::new()
        .with(Reader::registered(read, coverage))
        .expect("registered");
    let tracker = Arc::new(Mutex::new(ReadTracker::new()));
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll)).with_read_tracker(Arc::clone(&tracker));
    let call = ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new("read_file").expect("static tool name"),
        "{}".into(),
    );

    let outcome = futures_executor::block_on(dispatcher.dispatch(&call, &context()));
    assert!(outcome.is_success(), "the call itself succeeded");
    drop(dispatcher);

    Mutex::into_inner(Arc::into_inner(tracker).expect("the dispatcher is gone"))
        .expect("nothing panicked while recording")
}

#[test]
fn a_read_leaves_the_session_knowing_what_the_file_looked_like() {
    let tracker = tracked(Some(observation()), Some(ReadCoverage::FileShown));

    let record = tracker.lookup("/w/notes.txt").expect("the read was recorded");
    assert_eq!(record.content_hash, ContentHash::of(b"body\n"));
    assert_eq!(record.coverage, ReadCoverage::FileShown);
}

#[test]
fn a_snapshot_that_stopped_short_is_recorded_as_covering_no_file() {
    let tracker = tracked(Some(observation()), Some(ReadCoverage::Partial));

    let record = tracker.lookup("/w/notes.txt").expect("the read was recorded");
    assert!(
        !record.coverage.covers_file(),
        "the digest is of a prefix, so an overwrite has nothing to compare against"
    );
}

#[test]
fn a_call_that_read_nothing_leaves_the_session_knowing_nothing() {
    assert!(tracked(None, None).is_empty());
    assert!(
        tracked(None, Some(ReadCoverage::FileShown)).is_empty(),
        "coverage without a file names no path to record it under"
    );
}

#[test]
fn a_digest_without_coverage_is_not_recorded_as_a_read() {
    assert!(
        tracked(Some(observation()), None).is_empty(),
        "a record has to say how much of the file the digest describes"
    );
}
