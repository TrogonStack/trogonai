//! Which file tools a step may run side by side, and that they really overlap.
//!
//! A step runs its leading read-only calls together, up to the smallest
//! capacity any of them declares. A tool that only reads declares room for
//! several; every other file tool declares none, so writes stay in order.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::StreamExt;
use serde_json::json;
use trogonai_harness_contracts::{AllowAll, ToolRisk};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{FsError, OpenedRegularFile};
use trogonai_harness_tool_roles::test_components::FILE_TOOLS;
use trogonai_harness_tooling::Dispatcher;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, ToolStatus};

use crate::support::{Fixture, ReadHook, tool};

#[test]
fn reads_and_listings_run_beside_each_other() {
    let reading = ["read_file", "list_files"];
    let Some(registry) = Fixture::new(MemoryFileSystem::new()).registry_of(&reading) else {
        return;
    };
    for name in reading {
        let served = tool(&registry, name);
        assert!(served.runs_in_parallel(), "{name} runs beside its peers");
        assert!(served.parallel_capacity().get() > 1, "{name} admits more than one call");
    }
}

#[test]
fn no_file_tool_that_changes_a_file_runs_beside_another_call() {
    let Some(registry) = Fixture::new(MemoryFileSystem::new()).registry_of(&FILE_TOOLS) else {
        return;
    };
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

/// Holds every read of a file for [`READ_DELAY`] on a thread of its own, the
/// way a slow disk would, and records how many reads were held at once.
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

#[test]
fn two_slow_reads_wait_on_the_disk_at_the_same_time() {
    let paths = ["one.txt", "two.txt"];
    let files = paths.iter().fold(MemoryFileSystem::new(), |files, path| {
        files.with_file(format!("/w/{path}"), format!("text of {path}\n"))
    });
    let slow = Arc::new(SlowRead::default());
    let fixture = Fixture::new(files).observed(slow.clone());
    let Some(registry) = fixture.registry("read_file") else {
        return;
    };
    // A step runs its leading reads as many at once as the tool declares.
    let capacity = tool(&registry, "read_file").parallel_capacity().get();
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll));

    let outcomes: Vec<_> = block_on(
        futures_util::stream::iter(paths.iter().map(|path| {
            let mut context = fixture.context();
            context.call_id = ToolCallId::new(format!("read-{path}")).expect("id");
            let call = ToolCall::local(
                context.call_id.clone(),
                ToolName::new("read_file").expect("tool"),
                json!({ "path": path }).to_string(),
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

    for (path, outcome) in paths.iter().zip(&outcomes) {
        assert_eq!(outcome.status, ToolStatus::Success, "{path}: {}", outcome.content);
        assert!(
            outcome.content.contains(&format!("text of {path}")),
            "{path}: {}",
            outcome.content
        );
    }
    // One after the other, each read would wait alone and the pair would take
    // twice as long as one; together they wait on the disk side by side.
    assert_eq!(slow.most_held.load(Ordering::SeqCst), paths.len(), "reads held at once");
}
