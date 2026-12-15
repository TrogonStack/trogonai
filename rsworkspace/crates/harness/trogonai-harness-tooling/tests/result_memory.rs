#![allow(clippy::expect_used)]

//! What dispatch remembers about a result the model can no longer see whole.
//!
//! The transcript keeps the clamped text and nothing else. A result cut at the
//! cap and a result that happened to be exactly that long read identically to
//! anything looking at the transcript afterwards, and the file-mutation contract
//! that asks whether an edit was authorized against everything the model saw is
//! one of the things looking.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    AllowAll, PermissionMode, PermissionTarget, ReadCoverage, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk,
    ToolSpec,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Dispatcher, OutputLimit, Registry};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolName, ToolResultMemory};

const SECRET: &str = "GITHUB_TOKEN=gh\x70_0123456789abcdefghijklmnopqrstuvwxyz";

/// A tool that answers with whatever it was built with.
struct Fixed {
    spec: ToolSpec,
    output: String,
    coverage: Option<ReadCoverage>,
}

impl Fixed {
    fn registered(output: impl Into<String>, coverage: Option<ReadCoverage>) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new("read_file").expect("static tool name"),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            output: output.into(),
            coverage,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Fixed {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let outcome = ToolOutcome::text(self.output.clone());
        Ok(match self.coverage {
            Some(coverage) => outcome.covering(coverage),
            None => outcome,
        })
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

fn remembered(output: impl Into<String>, coverage: Option<ReadCoverage>, limit: OutputLimit) -> ToolResultMemory {
    let registry = Registry::new()
        .with(Fixed::registered(output, coverage))
        .expect("registered");
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll)).with_limit(limit);
    let call = ToolCall::local(
        ToolCallId::new("c1").expect("static call id"),
        ToolName::new("read_file").expect("static tool name"),
        "{}".into(),
    );
    futures_executor::block_on(dispatcher.dispatch(&call, &context())).memory
}

#[test]
fn a_secret_shaped_result_keeps_its_lengths_without_truncation() {
    let memory = remembered(format!("config: {SECRET}"), None, OutputLimit::DEFAULT);
    assert!(!memory.was_truncated());
    assert_eq!(memory.stored_output_bytes(), memory.output_bytes());
}

#[test]
fn a_capped_result_remembers_how_large_it_really_was() {
    let memory = remembered("a".repeat(4000), None, OutputLimit { max_bytes: 1024 });
    assert!(memory.was_truncated());
    assert_eq!(memory.output_bytes(), 4000);
    assert!(memory.stored_output_bytes() <= 1024);
}

#[test]
fn a_read_that_showed_a_window_says_so_in_what_dispatch_remembers() {
    let memory = remembered("1: line\n", Some(ReadCoverage::FileHashed), OutputLimit::DEFAULT);
    let coverage = memory.coverage().expect("a read reports its coverage");
    assert!(coverage.covers_file(), "the whole file was hashed");
    assert!(
        !coverage.covers_model_view(),
        "the model was shown less than the file, and an overwrite has to know"
    );
}

#[test]
fn a_call_that_read_no_file_reports_no_coverage_at_all() {
    let memory = remembered("done", None, OutputLimit::DEFAULT);
    assert_eq!(memory.coverage(), None);
}
