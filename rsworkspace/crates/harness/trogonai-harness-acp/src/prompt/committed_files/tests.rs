use trogonai_harness_contracts::mutation::MutationOperation;
use trogonai_harness_text::diff::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_tooling::mutation_apply::ChangeTrackerHandoff;
use trogonai_harness_types::UnixMillis;

use super::*;

fn a_committed_write() -> CommittedFileHandoff {
    let preview = FileChangePreview::new(
        PreviewPath::new("src/main.rs".to_owned(), 4, false).expect("a path with a basename"),
        vec![PreviewRow::Addition {
            new_line: Some(1),
            text: "fn main() {}".to_owned(),
        }],
        PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .expect("rows that agree with the summary");
    CommittedFileHandoff::new(
        preview,
        ChangeTrackerHandoff {
            operation: MutationOperation::Write,
            raw_path: "src/main.rs".to_owned(),
            previous_content: None,
            committed_content: trogonai_harness_types::ContentHash::of(b"fn main() {}\n"),
            committed_at: UnixMillis::new(1_700_000_000_000),
        },
    )
}

#[test]
fn neither_surface_is_drawn_a_second_time() {
    let report = futures_executor::block_on(ChangesTheClientDraws.publish(&a_committed_write()));
    assert_eq!(SecondarySinkOutcome::Skipped, report.diff);
    assert_eq!(SecondarySinkOutcome::Skipped, report.tracker);
}

#[test]
fn skipping_a_surface_is_not_failing_at_it() {
    let report = futures_executor::block_on(ChangesTheClientDraws.publish(&a_committed_write()));
    assert!(
        !report.degraded(),
        "a client that draws its own changes has lost nothing"
    );
}
