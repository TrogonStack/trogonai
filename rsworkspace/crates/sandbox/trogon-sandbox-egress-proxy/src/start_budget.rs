//! How long a lease proxy may take to start serving.
//!
//! A hung proxy sleeps; one on a busy host is ready to run and waits its turn. The two look the same on a clock, so
//! the time the proxy waited for a CPU is not charged to it, up to a ceiling on the whole start.

use std::path::Path;
use std::time::Duration;

/// How long a lease proxy may take to serve, not counting the time it waits for a CPU.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// The most a lease proxy may take to serve, however long it waits for a CPU.
pub const READY_CEILING: Duration = Duration::from_secs(60);

/// What the threads of a process have done with the CPU, added up. All zero where the kernel does not say, as outside
/// Linux, which leaves a proxy with [`READY_TIMEOUT`] of wall time.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CpuUse {
    ran: Duration,
    /// Finished waits only: the kernel counts a wait when the thread gets its CPU.
    waited: Duration,
    /// Some thread has a CPU or is waiting for one now.
    runnable: bool,
}

impl CpuUse {
    /// What the threads of process `pid` have done with the CPU.
    pub fn of(pid: u32) -> Self {
        Self::in_dir(&Path::new("/proc").join(pid.to_string()).join("task"))
    }

    /// A known CPU use, for a caller that already has the thread evidence.
    pub fn new(ran: Duration, waited: Duration, runnable: bool) -> Self {
        Self { ran, waited, runnable }
    }

    /// Reads every thread directory under `tasks`, adding up what each reports. A thread that exits while it is read
    /// adds nothing.
    fn in_dir(tasks: &Path) -> Self {
        let Ok(threads) = std::fs::read_dir(tasks) else {
            return Self::default();
        };
        threads
            .filter_map(|thread| {
                let dir = thread.ok()?.path();
                let schedstat = std::fs::read_to_string(dir.join("schedstat")).ok()?;
                let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
                Self::parse(&schedstat, &stat)
            })
            .fold(Self::default(), |sum, thread| Self {
                ran: sum.ran + thread.ran,
                waited: sum.waited + thread.waited,
                runnable: sum.runnable || thread.runnable,
            })
    }

    /// `schedstat` starts with the nanoseconds a thread ran and waited; in `stat` the state follows the name, which is
    /// in parentheses and may contain some.
    fn parse(schedstat: &str, stat: &str) -> Option<Self> {
        let mut nanos = schedstat.split_ascii_whitespace().map(str::parse);
        let (_, after_name) = stat.rsplit_once(')')?;
        Some(Self {
            ran: Duration::from_nanos(nanos.next()?.ok()?),
            waited: Duration::from_nanos(nanos.next()?.ok()?),
            runnable: after_name.trim_start().starts_with('R'),
        })
    }

    /// The part of `elapsed` that counts against the proxy. A runnable one may be in a wait the kernel has not counted
    /// yet, so it is charged only for what it ran.
    fn charge(self, elapsed: Duration) -> Duration {
        if self.runnable {
            return self.ran;
        }
        elapsed.saturating_sub(self.waited)
    }
}

/// Fails once a start has been charged [`READY_TIMEOUT`], or has taken [`READY_CEILING`] whatever it was charged.
pub fn check(elapsed: Duration, cpu_use: impl FnOnce() -> CpuUse) -> anyhow::Result<()> {
    if elapsed < READY_TIMEOUT {
        return Ok(());
    }
    let cpu = cpu_use();
    if elapsed < READY_CEILING && cpu.charge(elapsed) < READY_TIMEOUT {
        return Ok(());
    }
    anyhow::bail!(
        "the lease proxy did not start serving within {elapsed:.1?}; its threads ran for {:.1?} and waited {:.1?} for a CPU",
        cpu.ran,
        cpu.waited
    )
}

#[cfg(test)]
mod tests;
