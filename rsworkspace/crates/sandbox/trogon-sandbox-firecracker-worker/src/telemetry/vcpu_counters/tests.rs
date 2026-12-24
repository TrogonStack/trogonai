use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn current_tid() -> i32 {
    // SAFETY: SYS_gettid takes no arguments and cannot fail.
    unsafe { libc::syscall(libc::SYS_gettid) as i32 }
}

/// A fake lease cgroup whose `cgroup.threads` lists `tids`.
fn lease_cgroup(tids: &[i32]) -> Result<tempfile::TempDir, std::io::Error> {
    let dir = tempfile::tempdir()?;
    let listing: String = tids.iter().map(|tid| format!("{tid}\n")).collect();
    std::fs::write(dir.path().join("cgroup.threads"), listing)?;
    Ok(dir)
}

#[test]
fn a_full_running_time_is_not_scaled() {
    assert_eq!(scale(1_000, 50, 50), 1_000);
}

#[test]
fn a_multiplexed_count_is_extrapolated_to_the_enabled_time() {
    assert_eq!(scale(1_000, 100, 25), 4_000);
}

#[test]
fn an_event_that_never_ran_counts_nothing() {
    assert_eq!(scale(1_000, 100, 0), 0);
}

#[test]
fn an_extrapolation_past_u64_saturates() {
    assert_eq!(scale(u64::MAX, 3, 1), u64::MAX);
}

#[test]
fn totals_do_not_drop_when_multiplexing_eases() {
    let mut totals = ScaledTotals::default();
    // First interval: the group ran a quarter of the time, so 100 raw counts extrapolate to 400.
    assert_eq!(totals.advance([100; 4], 100, 25), [400; 4]);
    // Second interval: it ran the whole time and counted 50 more. Re-extrapolating the
    // lifetime (150 * 200 / 125 = 240) would drop below 400; adding the interval does not.
    assert_eq!(totals.advance([150; 4], 200, 125), [450; 4]);
}

#[test]
fn an_interval_the_group_never_ran_adds_nothing() {
    let mut totals = ScaledTotals::default();
    assert_eq!(totals.advance([10; 4], 10, 10), [10; 4]);
    assert_eq!(totals.advance([10; 4], 20, 10), [10; 4]);
}

#[test]
fn a_counter_reading_lower_than_before_adds_nothing() {
    let mut totals = ScaledTotals::default();
    assert_eq!(totals.advance([10; 4], 10, 10), [10; 4]);
    assert_eq!(totals.advance([5; 4], 20, 20), [10; 4]);
}

#[test]
fn threads_that_are_not_vcpus_get_no_counters() -> TestResult {
    let cgroup = lease_cgroup(&[current_tid()])?;
    let mut counters = VcpuCounters::default();
    let counts = counters.sample(&[("lease-a".to_owned(), cgroup.path().to_path_buf())]);
    assert_eq!(counts.get("lease-a"), Some(&VcpuCounts::default()));
    Ok(())
}

#[test]
fn a_lease_whose_cgroup_is_gone_is_left_out() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut counters = VcpuCounters::default();
    let counts = counters.sample(&[("lease-a".to_owned(), dir.path().join("removed"))]);
    assert!(counts.is_empty());
    Ok(())
}

#[test]
#[ignore = "needs hardware performance counters: a PMU and kernel.perf_event_paranoid <= 2"]
fn host_work_on_a_vcpu_thread_is_not_counted() -> TestResult {
    VcpuCounters::probe()?;
    let stop = Arc::new(AtomicBool::new(false));
    let (tid_tx, tid_rx) = mpsc::channel();
    let spinning = {
        let stop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("fc_vcpu 0".to_owned())
            .spawn(move || {
                let _ = tid_tx.send(current_tid());
                let mut state = 1_u64;
                while !stop.load(Ordering::Relaxed) {
                    state = std::hint::black_box(state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1));
                }
            })?
    };
    let tid = tid_rx.recv_timeout(Duration::from_secs(5))?;
    let cgroup = lease_cgroup(&[current_tid(), tid])?;
    let leases = [("lease-a".to_owned(), cgroup.path().to_path_buf())];
    let mut counters = VcpuCounters::default();

    counters.sample(&leases);
    assert_eq!(
        counters.leases.get("lease-a").map(|lease| lease.counted.len()),
        Some(1),
        "the thread named like a vCPU gets a counter group"
    );
    std::thread::sleep(Duration::from_millis(200));
    let busy = counters.sample(&leases).get("lease-a").copied().unwrap_or_default();
    stop.store(true, Ordering::Relaxed);
    let _ = spinning.join();
    // The thread never enters a guest, so guest-only counters see none of its busy loop.
    assert_eq!(busy, VcpuCounts::default());

    // A vCPU thread that leaves the cgroup keeps its counts in the lease's total.
    let without_thread = lease_cgroup(&[current_tid()])?;
    let leases = [("lease-a".to_owned(), without_thread.path().to_path_buf())];
    assert_eq!(counters.sample(&leases).get("lease-a").copied(), Some(busy));
    assert_eq!(counters.leases.get("lease-a").map(|lease| lease.counted.len()), Some(0));

    assert!(counters.sample(&[]).is_empty());
    assert!(
        counters.leases.is_empty(),
        "a lease that is no longer listed keeps no counters"
    );
    Ok(())
}
