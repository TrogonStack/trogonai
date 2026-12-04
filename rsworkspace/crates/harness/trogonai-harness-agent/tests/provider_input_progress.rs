//! Provider input accounting through the public turn accumulator.

use std::time::SystemTime;
use trogonai_harness_agent::telemetry::TurnSummaryAccumulator;
use trogonai_harness_types::{ProviderUsage, TokenCount};

fn report(turn: &mut TurnSummaryAccumulator, input: Option<u64>, ambiguous: bool) {
    turn.prepare_token_request();
    turn.reconcile_token_request(
        ProviderUsage {
            input_tokens: input,
            output_tokens: Some(9),
            ..Default::default()
        },
        ambiguous,
    );
}

#[test]
fn provider_input_replaces_the_local_prompt_estimate() {
    let mut turn = TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "a synthetic prompt");
    report(&mut turn, Some(17), false);
    assert_eq!(turn.token_progress().input, TokenCount::Exact(17));
}

#[test]
fn provider_input_sums_all_tool_steps_and_retries() {
    let mut turn = TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "a synthetic prompt");
    report(&mut turn, Some(17), false);
    report(&mut turn, Some(5), false);
    assert_eq!(turn.token_progress().input, TokenCount::Exact(22));
}

#[test]
fn missing_input_reports_never_invent_exact_totals() {
    for reports in [[None, Some(17)], [Some(17), None]] {
        let mut turn = TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "a synthetic prompt");
        for input in reports {
            report(&mut turn, input, false);
        }
        assert!(!turn.token_progress().input.is_exact());
        assert!(turn.token_progress().input.value() >= 17);
    }
}

#[test]
fn ambiguous_delivery_does_not_claim_exact_input() {
    let mut turn = TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "a synthetic prompt");
    report(&mut turn, Some(17), true);
    assert_eq!(turn.token_progress().input, TokenCount::Estimated(17));
}

#[test]
fn reported_zero_input_remains_exact() {
    let mut turn = TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "a synthetic prompt");
    report(&mut turn, Some(0), false);
    assert_eq!(turn.token_progress().input, TokenCount::Exact(0));
}

#[test]
fn a_failed_request_that_may_have_been_sent_downgrades_known_input() {
    let mut turn = TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "a synthetic prompt");
    report(&mut turn, Some(17), false);
    turn.prepare_token_request();
    turn.finish_token_request_without_usage(true);
    assert_eq!(turn.token_progress().input, TokenCount::Estimated(17));
}

#[test]
fn a_request_that_never_left_does_not_change_known_input() {
    let mut turn = TurnSummaryAccumulator::new(SystemTime::UNIX_EPOCH, "a synthetic prompt");
    report(&mut turn, Some(17), false);
    turn.prepare_token_request();
    turn.finish_token_request_without_usage(false);
    assert_eq!(turn.token_progress().input, TokenCount::Exact(17));
}
