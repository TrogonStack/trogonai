use std::num::NonZeroU32;

use trogonai_harness_gateway::{Capabilities, GatewayMetadata, ModelFeatures};
use trogonai_harness_types::{CompactedSummaryHistoryTurn, HistoryTurn};

use super::*;

fn capabilities(context_window: Option<u32>, max_output_tokens: Option<u32>) -> Capabilities {
    Capabilities::resolve(
        "acme/nonexistent",
        Some(&GatewayMetadata {
            reasoning: trogonai_harness_gateway::Reasoning::default(),
            features: ModelFeatures::default(),
            context_window: context_window.and_then(NonZeroU32::new),
            max_output_tokens: max_output_tokens.and_then(NonZeroU32::new),
        }),
    )
}

#[test]
fn the_budget_reserves_the_output_capacity_it_knows_about() {
    let cases: [(Option<u32>, Option<u32>, usize); 7] = [
        (Some(128_000), Some(32_000), 24_000),
        (Some(256_000), Some(64_000), 48_000),
        (Some(1_000_000), Some(128_000), 218_000),
        (Some(512_000), None, 128_000),
        (None, Some(32_000), DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS),
        (Some(32_000), Some(32_000), 1),
        (Some(32_000), Some(64_000), 1),
    ];
    for (context_window, max_output_tokens, expected) in cases {
        assert_eq!(
            history_context_budget_tokens(&capabilities(context_window, max_output_tokens)),
            expected,
            "window {context_window:?} output {max_output_tokens:?}"
        );
    }
    assert_eq!(
        history_context_budget_tokens(&Capabilities::default()),
        DEFAULT_HISTORY_CONTEXT_BUDGET_TOKENS
    );
}

#[test]
fn the_latest_compaction_count_is_the_highest_summary_seen() {
    let history = [
        HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("first", 1, 1)),
        HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("second", 2, 3)),
    ];
    assert_eq!(latest_compaction_count(&history), 3);
    assert_eq!(latest_compaction_count(&[]), 0);
}
