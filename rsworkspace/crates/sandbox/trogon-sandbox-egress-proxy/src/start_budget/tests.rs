use std::time::Duration;

use super::{CpuUse, READY_CEILING, READY_TIMEOUT, check};

const MOMENT: Duration = Duration::from_millis(1);

#[test]
fn a_sleeping_proxy_has_the_ready_timeout() {
    assert!(check(READY_TIMEOUT - MOMENT, CpuUse::default).is_ok());
    assert!(check(READY_TIMEOUT, CpuUse::default).is_err());
}

#[test]
fn missing_scheduler_evidence_falls_back_to_the_wall_timeout() {
    // A process the kernel cannot report on (gone, or no /proc) has no evidence to excuse its start.
    let missing = CpuUse::of(u32::MAX);
    assert_eq!(missing, CpuUse::default());
    assert!(check(READY_TIMEOUT - MOMENT, move || missing).is_ok());
    assert!(check(READY_TIMEOUT, move || missing).is_err());
}

#[test]
fn time_spent_waiting_for_a_cpu_is_not_charged() {
    let waited = Duration::from_secs(7);
    let cpu = || CpuUse::new(Duration::ZERO, waited, false);
    assert!(check(READY_TIMEOUT + waited - MOMENT, cpu).is_ok());
    assert!(check(READY_TIMEOUT + waited, cpu).is_err());
}

#[test]
fn a_wait_the_kernel_has_not_counted_yet_is_not_charged() {
    let cpu = || CpuUse::new(Duration::ZERO, Duration::ZERO, true);
    assert!(check(READY_TIMEOUT * 2, cpu).is_ok());
}

#[test]
fn a_proxy_that_spins_fails_once_it_has_run_for_the_ready_timeout() {
    let spinning = |ran| move || CpuUse::new(ran, Duration::ZERO, true);
    assert!(check(READY_TIMEOUT, spinning(READY_TIMEOUT - MOMENT)).is_ok());
    assert!(check(READY_TIMEOUT, spinning(READY_TIMEOUT)).is_err());
}

#[test]
fn a_proxy_that_only_waits_for_a_cpu_still_fails_at_the_ceiling() {
    let cpu = || CpuUse::new(Duration::ZERO, Duration::ZERO, true);
    assert!(check(READY_CEILING - MOMENT, cpu).is_ok());
    assert!(check(READY_CEILING, cpu).is_err());
}

#[test]
fn a_thread_is_read_from_its_schedstat_and_stat_lines() {
    let thread = |ran, waited, runnable| CpuUse::new(ran, waited, runnable);
    let schedstat = "160000000 9800000000 42\n";
    assert_eq!(
        CpuUse::parse(schedstat, "7 (a) R (b) R 1 7"),
        Some(thread(Duration::from_millis(160), Duration::from_millis(9800), true))
    );
    assert_eq!(
        CpuUse::parse(schedstat, "7 (a) R (b) S 1 7"),
        Some(thread(Duration::from_millis(160), Duration::from_millis(9800), false))
    );
    // A thread that has not waited for a CPU yet, as on an idle host, reports zero waited.
    assert_eq!(
        CpuUse::parse("160000000 0 42\n", "7 (a) R 1 7"),
        Some(thread(Duration::from_millis(160), Duration::ZERO, true))
    );
    assert_eq!(CpuUse::parse("", "7 (a) S 1 7"), None);
}

#[test]
fn threads_add_up_their_ran_and_waited_time() -> Result<(), Box<dyn std::error::Error>> {
    let tasks = tempfile::tempdir()?;
    let write = |name: &str, schedstat: &str, stat: &str| -> Result<(), Box<dyn std::error::Error>> {
        let dir = tasks.path().join(name);
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join("schedstat"), schedstat)?;
        std::fs::write(dir.join("stat"), stat)?;
        Ok(())
    };
    write("1", "500000000 0 0\n", "1 (a) R 1")?;
    write("2", "250000000 750000000 0\n", "2 (b) S 1")?;
    // A thread that exits while it is read adds nothing.
    std::fs::create_dir(tasks.path().join("3"))?;
    std::fs::write(tasks.path().join("3/stat"), "3 (c) S 1")?;

    assert_eq!(
        CpuUse::in_dir(tasks.path()),
        CpuUse {
            ran: Duration::from_millis(750),
            waited: Duration::from_millis(750),
            runnable: true,
        }
    );
    assert_eq!(CpuUse::in_dir(&tasks.path().join("missing")), CpuUse::default());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_live_process_reports_its_cpu_use() {
    let cpu = CpuUse::of(std::process::id());
    assert!(
        cpu.ran > Duration::ZERO,
        "the live process reports the CPU time it used: {cpu:?}"
    );
    assert!(cpu.runnable, "the thread running this test has a CPU: {cpu:?}");
}
