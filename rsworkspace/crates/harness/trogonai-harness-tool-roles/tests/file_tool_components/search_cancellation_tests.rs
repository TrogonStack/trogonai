//! A cancelled search stops where it is: it answers Cancelled, publishes none
//! of what it had collected, and abandons the host read it was waiting on.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde_json::json;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{CancelToken, FsError, OpenedRegularFile};
use trogonai_harness_tooling::DispatchOutcome;
use trogonai_harness_types::ToolStatus;
use trogonai_harness_workspace::grep::SCAN_WINDOW_BYTES;

use super::support::{DropFlag, Fixture, ReadHook};

const TARGET: &str = "/w/target.txt";

#[derive(Clone, Copy, PartialEq, Eq)]
enum At {
    /// Opening the search root.
    Root,
    /// The first scan window of the target.
    Scan,
    /// Reading the target's prefix for context lines.
    Context,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    /// The read completes, after cancelling.
    Returns,
    /// The read never completes, after cancelling.
    Waits,
}

/// Cancels the call at `at`, then returns the read or waits on it forever.
struct CancelAt {
    at: At,
    then: Then,
    cancel: CancelToken,
    reached: AtomicBool,
    abandoned: Arc<AtomicBool>,
}

impl CancelAt {
    async fn trip(&self) {
        self.reached.store(true, Ordering::SeqCst);
        self.cancel.cancel();
        if self.then == Then::Waits {
            let _guard = DropFlag(Arc::clone(&self.abandoned));
            std::future::pending::<()>().await;
        }
    }
}

#[async_trait]
impl ReadHook for CancelAt {
    async fn root(&self) -> Result<(), FsError> {
        if self.at == At::Root {
            self.trip().await;
        }
        Ok(())
    }

    async fn range(
        &self,
        file: &dyn OpenedRegularFile,
        path: &Path,
        offset: u64,
        limit: usize,
    ) -> Result<Vec<u8>, FsError> {
        let bytes = file.read_range(offset, limit).await?;
        if self.at == At::Scan && path == Path::new(TARGET) && offset == 0 {
            self.trip().await;
        }
        Ok(bytes)
    }

    async fn prefix(&self, file: &dyn OpenedRegularFile, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        let bytes = file.read_prefix(limit).await?;
        if self.at == At::Context && path == Path::new(TARGET) {
            self.trip().await;
        }
        Ok(bytes)
    }
}

/// Greps a target whose match sits in its first window and again past it.
fn grep_cancelled(at: At, then: Then, context_lines: u32) -> (DispatchOutcome, Arc<CancelAt>) {
    let target = format!("alpha first\n{}\nalpha last\n", "x".repeat(2 * SCAN_WINDOW_BYTES));
    let files = MemoryFileSystem::new()
        .with_file(TARGET, target)
        .with_file("/w/a-earlier.txt", "alpha earlier\n");
    let cancel = CancelToken::new();
    let hook = Arc::new(CancelAt {
        at,
        then,
        cancel: cancel.clone(),
        reached: AtomicBool::new(false),
        abandoned: Arc::new(AtomicBool::new(false)),
    });
    let result = Fixture::new(files)
        .observed(hook.clone())
        .cancelled_by(cancel)
        .run("grep_files", json!({"pattern":"alpha", "context_lines":context_lines}));
    assert!(hook.reached.load(Ordering::SeqCst), "the search reached the read");
    (result, hook)
}

/// Whether the held read is dropped within a few seconds of the answer.
///
/// The call answers Cancelled as soon as its token trips; the search winding
/// down on its own thread drops the read it held a moment later. A read that
/// is still held after this long is one nothing will ever drop.
fn abandoned_soon(hook: &CancelAt) -> bool {
    for _ in 0..50 {
        if hook.abandoned.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

fn assert_cancelled_with_no_hits(result: &DispatchOutcome) {
    assert_eq!(result.status, ToolStatus::Cancelled, "{}", result.content);
    for collected in ["alpha first", "alpha last", "alpha earlier"] {
        assert!(!result.content.contains(collected), "{}", result.content);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn cancelling_during_a_context_read_answers_cancelled_with_no_hits() {
    let (result, _) = grep_cancelled(At::Context, Then::Returns, 1);
    assert_cancelled_with_no_hits(&result);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn cancelling_between_the_scan_windows_of_one_file_answers_cancelled_with_no_hits() {
    let (result, _) = grep_cancelled(At::Scan, Then::Returns, 0);
    assert_cancelled_with_no_hits(&result);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_pending_data_read_is_dropped_on_cancel() {
    let (result, hook) = grep_cancelled(At::Scan, Then::Waits, 0);
    assert_cancelled_with_no_hits(&result);
    assert!(abandoned_soon(&hook), "the held read was never dropped");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_pending_context_read_is_dropped_on_cancel() {
    let (result, hook) = grep_cancelled(At::Context, Then::Waits, 1);
    assert_cancelled_with_no_hits(&result);
    assert!(abandoned_soon(&hook), "the held read was never dropped");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_pending_root_open_is_dropped_on_cancel() {
    let (result, hook) = grep_cancelled(At::Root, Then::Waits, 0);
    assert_cancelled_with_no_hits(&result);
    assert!(abandoned_soon(&hook), "the held read was never dropped");
}
