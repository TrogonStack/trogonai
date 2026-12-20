use std::time::Duration;

use super::{CpuUse, check};
use crate::constants::{READY_CEILING, READY_TIMEOUT};

const MOMENT: Duration = Duration::from_millis(1);

#[test]
fn a_sleeping_proxy_has_the_ready_timeout() {
    assert!(check(READY_TIMEOUT - MOMENT, CpuUse::default).is_ok());
    assert!(check(READY_TIMEOUT, CpuUse::default).is_err());
}

#[test]
fn time_spent_waiting_for_a_cpu_is_not_charged() {
    let waited = Duration::from_secs(7);
    let cpu = || CpuUse {
        waited,
        ..CpuUse::default()
    };
    assert!(check(READY_TIMEOUT + waited - MOMENT, cpu).is_ok());
    assert!(check(READY_TIMEOUT + waited, cpu).is_err());
}

#[test]
fn a_wait_the_kernel_has_not_counted_yet_is_not_charged() {
    let cpu = || CpuUse {
        runnable: true,
        ..CpuUse::default()
    };
    assert!(check(READY_TIMEOUT * 2, cpu).is_ok());
}

#[test]
fn a_proxy_that_spins_fails_once_it_has_run_for_the_ready_timeout() {
    let spinning = |ran| {
        move || CpuUse {
            ran,
            runnable: true,
            ..CpuUse::default()
        }
    };
    assert!(check(READY_TIMEOUT, spinning(READY_TIMEOUT - MOMENT)).is_ok());
    assert!(check(READY_TIMEOUT, spinning(READY_TIMEOUT)).is_err());
}

#[test]
fn a_proxy_that_only_waits_for_a_cpu_still_fails_at_the_ceiling() {
    let cpu = || CpuUse {
        runnable: true,
        ..CpuUse::default()
    };
    assert!(check(READY_CEILING - MOMENT, cpu).is_ok());
    assert!(check(READY_CEILING, cpu).is_err());
}

#[test]
fn a_thread_is_read_from_its_schedstat_and_stat_lines() {
    let thread = |runnable| CpuUse {
        ran: Duration::from_millis(160),
        waited: Duration::from_millis(9800),
        runnable,
    };
    let schedstat = "160000000 9800000000 42\n";
    assert_eq!(CpuUse::parse(schedstat, "7 (a) R (b) R 1 7"), Some(thread(true)));
    assert_eq!(CpuUse::parse(schedstat, "7 (a) R (b) S 1 7"), Some(thread(false)));
    assert_eq!(CpuUse::parse("", "7 (a) S 1 7"), None);
}

#[cfg(target_os = "linux")]
#[test]
fn a_live_process_reports_its_cpu_use() {
    let cpu = CpuUse::of(std::process::id());
    assert!(cpu.ran > Duration::ZERO && cpu.waited > Duration::ZERO, "{cpu:?}");
    assert!(cpu.runnable, "the thread running this test has a CPU: {cpu:?}");
}
