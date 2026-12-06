use std::time::Instant;

use super::compaction_quality_corpus;
use crate::context_compaction_state::mark_summary_diagnostics;

/// Measures the diagnostics pass against the public corpus and compares
/// it to the pre-change compactor, which rendered `raw_summary` verbatim
/// with no checks at all (context cost zero, latency zero, and zero
/// surfaced continuation-quality issues, by construction).
///
/// Numbers observed on this run are recorded in the worklist receipt
/// rather than asserted exactly, since they are measurements, not a
/// contract; the structural assertions below are the contract.
#[test]
fn compaction_quality_measurement_against_the_pre_change_compactor() {
    let corpus = compaction_quality_corpus();

    let started = Instant::now();
    const ITERATIONS: usize = 200;
    let mut total_marked_bytes = 0usize;
    let mut total_raw_bytes = 0usize;
    let mut total_issues_surfaced = 0usize;
    let mut per_case = Vec::new();

    for _ in 0..ITERATIONS {
        total_marked_bytes = 0;
        total_raw_bytes = 0;
        total_issues_surfaced = 0;
        per_case.clear();
        for case in &corpus {
            let (marked, counts) = mark_summary_diagnostics(&case.raw_summary, &case.source, &case.retained);
            total_raw_bytes += case.raw_summary.len();
            total_marked_bytes += marked.len();
            let issues =
                counts.unverified_quotes + counts.no_source + counts.failed_as_success + counts.unsupported_identifiers;
            total_issues_surfaced += issues;
            per_case.push((case.name, issues, marked.len() - case.raw_summary.len()));
        }
    }
    let elapsed = started.elapsed();

    // Pre-change baseline: the compactor emitted `raw_summary` as-is, so
    // its context cost and latency contribution for this pass were both
    // zero, and it surfaced none of these issues (there was no check).
    let pre_change_context_cost = 0usize;
    let pre_change_latency = std::time::Duration::ZERO;
    let pre_change_issues_surfaced = 0usize;

    let context_cost_delta = total_marked_bytes - total_raw_bytes;
    let latency_per_pass = elapsed / u32::try_from(ITERATIONS).expect("bounded iterations");

    eprintln!(
        "compaction-quality measurement over {} cases, {ITERATIONS} timed iterations:\n\
             context cost delta vs pre-change, one pass over the corpus: +{context_cost_delta} bytes\n\
             latency per pass over the corpus: {latency_per_pass:?} (pre-change: {pre_change_latency:?})\n\
             continuation-quality issues surfaced per pass: {total_issues_surfaced} (pre-change: {pre_change_issues_surfaced})",
        corpus.len(),
    );
    for (name, issues, bytes) in &per_case {
        eprintln!("  case {name}: issues={issues} added_bytes={bytes}");
    }

    // The corpus is designed so three failure modes (missing citation,
    // failed-as-success, missing source) fire exactly once each per
    // pass, while the grounding cases (exact quote, retained context)
    // and the supersession case fire zero times; this is the structural
    // contract, independent of the exact byte or timing numbers above.
    assert_eq!(total_issues_surfaced, 3);
    assert!(context_cost_delta > pre_change_context_cost);
}
