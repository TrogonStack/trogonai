#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Explicit completion must not rank a partial directory as globally complete.

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_workspace::{
    CompletionError, DirectoryCompletionJob, DirectoryCompletionStatus, PathCompleter, WorkspaceAccess, WorkspaceRoot,
    WorkspaceRuntime,
};

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").unwrap()
}

#[derive(Default)]
struct CompletionBinding {
    request: Option<u64>,
    staged: Vec<(
        trogonai_harness_workspace::DirectoryCompletionStatus,
        Option<trogonai_harness_workspace::DirectoryCompletionRows>,
    )>,
}

impl trogonai_harness_workspace::DirectoryCompletionBinding for CompletionBinding {
    fn directory_completion_eligible(&self) -> bool {
        true
    }
    fn directory_request(&self) -> Option<u64> {
        self.request
    }
    fn set_directory_request(&mut self, id: Option<u64>) {
        self.request = id;
    }
    fn mark_lookup_dirty(&mut self) {}
    fn binding_identity(&self) -> trogonai_harness_workspace::DirectoryCompletionIdentity {
        trogonai_harness_workspace::DirectoryCompletionIdentity {
            episode: 1,
            scope_epoch: 1,
            at_offset: 0,
            token_start: 0,
            replace_end: 7,
            quoted: false,
            raw: b"./file".to_vec(),
            query: b"./file".to_vec(),
        }
    }
    fn stage_directory_lookup(
        &mut self,
        status: trogonai_harness_workspace::DirectoryCompletionStatus,
        rows: Option<trogonai_harness_workspace::DirectoryCompletionRows>,
    ) {
        self.staged.push((status, rows));
    }
    fn scope_epoch(&self) -> u64 {
        1
    }
}

#[test]
fn actual_directory_workers_stage_unavailable_for_acquisition_limits_and_ready_for_complete_lists() {
    for (children, expected) in [
        (4097, DirectoryCompletionStatus::Unavailable),
        (3, DirectoryCompletionStatus::Ready),
    ] {
        let mut job = DirectoryCompletionJob::new(Arc::new(wide_files(children)));
        let mut binding = CompletionBinding::default();
        job.schedule(&mut binding, "/w", None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !job.harvest(&mut binding, true) {
            assert!(std::time::Instant::now() < deadline, "directory worker did not finish");
            std::thread::yield_now();
        }
        let (status, rows) = binding.staged.last().expect("published worker status");
        assert_eq!(*status, expected);
        if expected == DirectoryCompletionStatus::Unavailable {
            assert!(
                rows.is_none(),
                "incomplete global ranking must never stage selectable rows"
            );
        } else {
            assert_eq!(rows.as_ref().unwrap().results().len(), children);
        }
    }
}

fn wide_files(count: usize) -> MemoryFileSystem {
    (0..count).fold(MemoryFileSystem::new().with_directory("/w"), |files, index| {
        files.with_file(format!("/w/file-{index:05}.txt"), "content")
    })
}

#[test]
fn explicit_completion_refuses_an_incomplete_global_ranking() {
    block_on(async {
        let completer = PathCompleter::new(Arc::new(wide_files(4097)));
        let result = completer
            .complete_cancellable(&root(), "./file", 1, &CancelToken::new())
            .await;
        assert_eq!(result, Err(CompletionError::AcquisitionLimit));
    });
}

#[test]
fn no_matching_name_does_not_hide_an_incomplete_directory() {
    block_on(async {
        let completer = PathCompleter::new(Arc::new(wide_files(4097)));
        let result = completer
            .complete_cancellable(&root(), "./absent", 8, &CancelToken::new())
            .await;
        assert_eq!(result, Err(CompletionError::AcquisitionLimit));
    });
}

#[test]
fn the_public_runtime_refuses_partial_explicit_completion() {
    block_on(async {
        let runtime = WorkspaceRuntime::new(root(), WorkspaceAccess::empty(false), Arc::new(wide_files(4097)), false);
        let result = runtime.file_completions("./file", 1).await;
        assert!(
            result.is_err(),
            "runtime must not adopt partial explicit rows: {result:?}"
        );
    });
}

#[test]
fn an_exact_capacity_complete_directory_still_ranks_the_best_match() {
    block_on(async {
        let completer = PathCompleter::new(Arc::new(wide_files(4096)));
        let rows = completer
            .complete_cancellable(&root(), "./file-04095.txt", 1, &CancelToken::new())
            .await
            .expect("exact raw capacity is complete");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, "./file-04095.txt");
    });
}

#[test]
fn cancellation_and_a_missing_parent_keep_their_existing_outcomes() {
    block_on(async {
        let completer = PathCompleter::new(Arc::new(wide_files(1)));
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(
            completer.complete_cancellable(&root(), "./file", 8, &cancel).await,
            Err(CompletionError::Cancelled),
        );
        assert_eq!(
            completer
                .complete_cancellable(&root(), "./missing/file", 8, &CancelToken::new())
                .await,
            Err(CompletionError::PathUnavailable),
        );
    });
}
