//! Which file tools a step may run side by side, and that they really overlap.
//!
//! A step runs its leading read-only calls together, up to the smallest
//! capacity any of them has. A tool that only reads, and may be read again,
//! gets the host's default read-group capacity without declaring one; every
//! other file tool runs alone, so writes stay in order.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::StreamExt;
use serde_json::{Value, json};
use trogonai_harness_contracts::{AllowAll, ToolRisk};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{FsError, OpenedRegularFile};
use trogonai_harness_tool_roles::test_components::FILE_TOOLS;
use trogonai_harness_tooling::Dispatcher;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, ToolStatus};

use crate::support::{Fixture, ReadHook, tool};

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn reads_listings_and_searches_run_beside_each_other() {
    let reading = ["read_file", "list_files", "grep_files", "glob_files"];
    let registry = Fixture::new(MemoryFileSystem::new()).registry_of(&reading);
    for name in reading {
        let served = tool(&registry, name);
        assert!(served.runs_in_parallel(), "{name} runs beside its peers");
        assert!(served.parallel_capacity().get() > 1, "{name} admits more than one call");
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn no_file_tool_that_changes_a_file_runs_beside_another_call() {
    let registry = Fixture::new(MemoryFileSystem::new()).registry_of(&FILE_TOOLS);
    let mut changing = Vec::new();
    for name in FILE_TOOLS {
        let served = tool(&registry, name);
        if served.spec().risk != ToolRisk::ReadOnly {
            assert!(!served.runs_in_parallel(), "{name} changes files, so it runs alone");
            changing.push(name);
        }
    }
    assert!(changing.contains(&"write_file"), "checked {changing:?}");
}

/// Holds every read of a file, and every directory listing a search walks,
/// for [`READ_DELAY`] on a thread of its own, the way a slow disk would, and
/// records how many were held at once.
#[derive(Default)]
struct SlowRead {
    held: AtomicUsize,
    most_held: AtomicUsize,
}

const READ_DELAY: Duration = Duration::from_millis(200);

impl SlowRead {
    async fn wait(&self) {
        let held = self.held.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_held.fetch_max(held, Ordering::SeqCst);
        let (done, waited) = futures_channel::oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(READ_DELAY);
            let _ = done.send(());
        });
        let _ = waited.await;
        self.held.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl ReadHook for SlowRead {
    async fn listing(&self, _path: &Path) -> Result<(), FsError> {
        self.wait().await;
        Ok(())
    }

    async fn range(
        &self,
        file: &dyn OpenedRegularFile,
        _path: &Path,
        offset: u64,
        limit: usize,
    ) -> Result<Vec<u8>, FsError> {
        self.wait().await;
        file.read_range(offset, limit).await
    }

    async fn prefix(&self, file: &dyn OpenedRegularFile, _path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        self.wait().await;
        file.read_prefix(limit).await
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn two_slow_reads_wait_on_the_disk_at_the_same_time() {
    let files = MemoryFileSystem::new()
        .with_file("/w/one.txt", "text of one\n")
        .with_file("/w/two.txt", "text of two\n");
    // One after the other, each read would wait alone and the pair would take
    // twice as long as one; together they wait on the disk side by side.
    run_as_one_step(
        files,
        &[
            ("read_file", json!({ "path": "one.txt" }), "text of one"),
            ("read_file", json!({ "path": "two.txt" }), "text of two"),
        ],
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_grep_a_glob_and_a_read_wait_on_the_disk_at_the_same_time() {
    let files = MemoryFileSystem::new()
        .with_file("/w/one.txt", "needle in one\n")
        .with_file("/w/two.txt", "text of two\n");
    run_as_one_step(
        files,
        &[
            ("grep_files", json!({ "pattern": "needle" }), "one.txt"),
            ("glob_files", json!({ "pattern": "*.txt" }), "two.txt"),
            ("read_file", json!({ "path": "two.txt" }), "text of two"),
        ],
    );
}

/// Dispatches `batch` the way a step runs its leading read-only calls,
/// together up to the smallest capacity among them, over `files` on a slow
/// disk. Checks each call's output holds its expected text and that every
/// call waited on the disk at once. Does nothing when the components are not
/// built.
fn run_as_one_step(files: MemoryFileSystem, batch: &[(&str, Value, &str)]) {
    let slow = Arc::new(SlowRead::default());
    let fixture = Fixture::new(files).observed(slow.clone());
    let mut names: Vec<_> = batch.iter().map(|(name, _, _)| *name).collect();
    names.sort_unstable();
    names.dedup();
    let registry = fixture.registry_of(&names);
    let capacity = names
        .iter()
        .map(|name| tool(&registry, name).parallel_capacity().get())
        .min()
        .expect("a batch");
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll));

    let outcomes: Vec<_> = block_on(
        futures_util::stream::iter(batch.iter().enumerate().map(|(index, (name, arguments, _))| {
            let mut context = fixture.context();
            context.call_id = ToolCallId::new(format!("call-{index}")).expect("id");
            let call = ToolCall::local(
                context.call_id.clone(),
                ToolName::new(*name).expect("tool"),
                arguments.to_string(),
            );
            let invocation = fixture.invocation(&call);
            let dispatcher = &dispatcher;
            async move {
                dispatcher
                    .dispatch_with_invocation(&call, &context, Some(invocation))
                    .await
            }
        }))
        .buffered(capacity)
        .collect(),
    );

    for ((name, _, expected), outcome) in batch.iter().zip(&outcomes) {
        assert_eq!(outcome.status, ToolStatus::Success, "{name}: {}", outcome.content);
        assert!(outcome.content.contains(expected), "{name}: {}", outcome.content);
    }
    assert_eq!(slow.most_held.load(Ordering::SeqCst), batch.len(), "calls held at once");
}
