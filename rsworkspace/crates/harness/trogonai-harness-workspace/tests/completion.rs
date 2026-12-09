#![allow(clippy::expect_used)]
//! Public path completion ranking and highlight guarantees.

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_workspace::{
    CandidateKind, MatchSpan, PathCompleter, WorkspaceAccess, WorkspaceRoot, WorkspaceRuntime,
};

#[test]
fn explicit_path_completion_matches_fuzzy_names_only_in_the_named_parent() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w")
            .with_directory("/home/Desktop")
            .with_file("/home/unrelated/Desktop.txt", "");
        let root = WorkspaceRoot::new("/w").expect("an absolute root");
        let completer = PathCompleter::new(Arc::new(files)).with_home("/home");

        for (query, expected_spans) in [
            (
                "~/ktop",
                vec![MatchSpan {
                    byte_start: 5,
                    byte_end: 9,
                }],
            ),
            (
                "~/dsktp",
                vec![
                    MatchSpan {
                        byte_start: 2,
                        byte_end: 3,
                    },
                    MatchSpan {
                        byte_start: 4,
                        byte_end: 7,
                    },
                    MatchSpan {
                        byte_start: 8,
                        byte_end: 9,
                    },
                ],
            ),
        ] {
            let found = completer
                .complete(&root, query, 8)
                .await
                .expect("the parent can be listed");

            assert_eq!(found.len(), 1, "{query}");
            assert_eq!(found[0].path, "~/Desktop");
            assert_eq!(found[0].kind, CandidateKind::Directory);
            assert_eq!(found[0].matched_spans, expected_spans, "{query}");
        }
    });
}

#[test]
fn the_public_workspace_completion_route_keeps_the_best_fuzzy_name_at_the_limit() {
    block_on(async {
        let files = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/w")
                .with_directory("/w/Desktop")
                .with_directory("/w/ktop")
                .with_directory("/w/OtherDesktop"),
        );
        let runtime = WorkspaceRuntime::new(
            WorkspaceRoot::new("/w").expect("an absolute root"),
            WorkspaceAccess::empty(false),
            files,
            false,
        );

        for (query, expected) in [("./ktop", "./ktop"), ("./dsktp", "./Desktop")] {
            let found = runtime
                .file_completions(query, 1)
                .await
                .expect("the parent can be listed");

            assert_eq!(found.len(), 1, "{query}");
            assert_eq!(found[0].path, expected);
        }
    });
}

#[test]
fn fuzzy_name_highlights_preserve_utf8_boundaries_and_the_display_prefix() {
    block_on(async {
        let files = MemoryFileSystem::new()
            .with_directory("/w")
            .with_file("/w/src/Ärger-file.txt", "");
        let root = WorkspaceRoot::new("/w").expect("an absolute root");
        let found = PathCompleter::new(Arc::new(files))
            .complete(&root, "./src/ärf", 8)
            .await
            .expect("the parent can be listed");

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "./src/Ärger-file.txt");
        assert_eq!(
            found[0].matched_spans,
            [
                MatchSpan {
                    byte_start: 6,
                    byte_end: 9,
                },
                MatchSpan {
                    byte_start: 13,
                    byte_end: 14,
                },
            ]
        );
    });
}
