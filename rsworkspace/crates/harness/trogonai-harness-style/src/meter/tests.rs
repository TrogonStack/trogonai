use std::time::{Duration, SystemTime};

use super::*;

fn usage(input: u64, output: u64, charged_micros: Option<u64>) -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        charged_micros,
        ..ProviderUsage::default()
    }
}

#[test]
fn a_priced_call_reads_context_total_cost_and_time() {
    let mut meter = Meter::new();

    let line = meter.record(&usage(12_000, 345, Some(12_345)), Duration::from_millis(4_200));

    assert_eq!(
        line.to_string(),
        "[call 1] context 12000 tokens, total 12345 tokens, cost $0.0123, 4.20s"
    );
}

#[test]
fn totals_run_across_calls_while_context_is_per_call() {
    let mut meter = Meter::new();
    meter.record(&usage(1_000, 200, Some(1_000)), Duration::from_millis(1_000));

    let line = meter.record(&usage(1_500, 300, Some(2_500)), Duration::from_millis(2_500));

    assert_eq!(
        line.to_string(),
        "[call 2] context 1500 tokens, total 3000 tokens, cost $0.0035, 2.50s"
    );
}

#[test]
fn a_call_without_a_charge_leaves_cost_out_from_then_on() {
    let mut meter = Meter::new();
    meter.record(&usage(100, 10, None), Duration::ZERO);

    let line = meter.record(&usage(200, 20, Some(5_000)), Duration::from_millis(10));

    assert_eq!(line.cost_micros, None);
    assert_eq!(line.to_string(), "[call 2] context 200 tokens, total 330 tokens, 0.01s");
}

#[test]
fn an_unreported_context_says_so() {
    let mut meter = Meter::new();

    let line = meter.record(&ProviderUsage::default(), Duration::from_millis(50));

    assert_eq!(line.to_string(), "[call 1] context unknown, total 0 tokens, 0.05s");
}

#[test]
fn dollars_round_to_four_decimals() {
    assert_eq!(dollars(0), "$0.0000");
    assert_eq!(dollars(49), "$0.0000");
    assert_eq!(dollars(50), "$0.0001");
    assert_eq!(dollars(1_234_567), "$1.2346");
}

fn cached_usage(input: u64, output: u64, cached: u64, charged_micros: Option<u64>) -> ProviderUsage {
    ProviderUsage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_tokens: Some(cached),
        charged_micros,
        ..ProviderUsage::default()
    }
}

#[test]
fn a_completed_step_names_context_tokens_and_elapsed_minutes() {
    let mut meter = StepMeter::new();
    let started = SystemTime::UNIX_EPOCH;

    let line = meter.record(&cached_usage(1_200, 30, 200, Some(1_000)), None, started, started);

    assert_eq!(
        line.to_string(),
        "[step 1] context 1200 tokens, in 1200, cached 200, out 30, cost $0.0010, 0.0 min"
    );
}

#[test]
fn step_totals_run_across_completed_steps() {
    let mut meter = StepMeter::new();
    let started = SystemTime::UNIX_EPOCH;
    meter.record(&cached_usage(1_200, 30, 200, None), None, started, started);

    let line = meter.record(
        &cached_usage(1_200, 30, 200, None),
        Some(200_000),
        started,
        started + Duration::from_secs(90),
    );

    assert_eq!(
        line.to_string(),
        "[step 2] context 1200 of 200000 tokens, in 2400, cached 400, out 60, 1.5 min"
    );
}
