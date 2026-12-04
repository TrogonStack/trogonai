use std::time::Duration;

use super::*;
use crate::findings::test_readings::{after, start};

/// The shape of a 5 s window at the given rates, as measured in the #1618 lab.
fn shape_of(cpu_rate: f64, ipc: f64, llc_mpki: f64) -> Option<Shape> {
    let before = start("lease-a");
    let next = after(&before, 5.0, cpu_rate, ipc, llc_mpki);
    SampleWindow::between(&before, &next, Duration::from_secs(5)).and_then(|window| window.shape())
}

#[test]
fn a_scratchpad_loop_is_cache_bound_at_any_duty_cycle() {
    assert_eq!(shape_of(2.00, 0.82, 0.01), Some(Shape::CacheBoundPow), "full");
    assert_eq!(
        shape_of(1.00, 0.84, 0.01),
        Some(Shape::CacheBoundPow),
        "50% duty or one vCPU"
    );
    assert_eq!(shape_of(0.50, 0.83, 0.05), Some(Shape::CacheBoundPow), "25% duty");
}

#[test]
fn a_dependent_read_chain_is_memory_hard() {
    assert_eq!(shape_of(1.00, 0.03, 230.0), Some(Shape::MemoryHardPow));
}

#[test]
fn the_benign_workloads_match_no_shape() {
    for (name, cpu_rate, ipc, llc_mpki) in [
        ("integer loop", 2.00, 2.23, 0.00),
        ("matrix multiply", 1.99, 2.88, 0.02),
        ("sort", 1.99, 0.63, 12.0),
        ("in-cache hash map", 1.99, 0.70, 30.0),
        ("hash join", 1.99, 0.32, 111.0),
    ] {
        assert_eq!(shape_of(cpu_rate, ipc, llc_mpki), None, "{name}");
    }
}

#[test]
fn a_rep_movsb_copy_loop_looks_memory_hard() {
    // Documented false positive: one retired instruction per copy collapses IPC.
    assert_eq!(shape_of(1.99, 0.0001, 5000.0), Some(Shape::MemoryHardPow));
}

#[test]
fn an_idle_or_barely_busy_lease_matches_nothing() {
    assert_eq!(shape_of(0.00, 0.02, 1000.0), None);
    assert_eq!(shape_of(0.20, 0.82, 0.01), None);
}

#[test]
fn a_window_without_hardware_counts_cannot_be_classified() {
    let before = start("lease-a");
    let mut next = after(&before, 5.0, 2.0, 0.82, 0.01);
    next.vcpu = None;
    assert_eq!(SampleWindow::between(&before, &next, Duration::from_secs(5)), None);
}

#[test]
fn counters_that_went_backwards_make_no_window() {
    let before = after(&start("lease-a"), 5.0, 2.0, 0.82, 0.01);
    assert_eq!(
        SampleWindow::between(&before, &start("lease-a"), Duration::from_secs(5)),
        None
    );
}

#[test]
fn rates_are_per_second_of_wall_time() -> Result<(), &'static str> {
    let before = start("lease-a");
    let next = after(&before, 10.0, 1.5, 0.8, 0.0);
    let window = SampleWindow::between(&before, &next, Duration::from_secs(10)).ok_or("no window")?;
    assert!((window.cpu_seconds - 15.0).abs() < 1e-6, "{window:?}");
    assert!((window.cpu_rate - 1.5).abs() < 1e-6, "{window:?}");
    assert!((window.ipc - 0.8).abs() < 1e-6, "{window:?}");
    Ok(())
}
