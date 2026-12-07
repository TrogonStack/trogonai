//! What the operating system says about memory, processes and disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where the daemon learns free memory: the OS, or a file holding a number of MB (for tests).
#[derive(Clone, Debug)]
pub enum MemorySource {
    Os,
    File(PathBuf),
}

impl MemorySource {
    pub fn available_mb(&self) -> Option<u64> {
        match self {
            MemorySource::Os => os_available_mb(),
            MemorySource::File(p) => std::fs::read_to_string(p).ok()?.trim().parse().ok(),
        }
    }
}

/// Where the daemon learns memory pressure: Linux PSI, or a file holding the
/// `some avg10` percentage (for tests).
#[derive(Clone, Debug)]
pub enum PressureSource {
    Os,
    File(PathBuf),
}

impl PressureSource {
    /// Share of the last 10 s in which some task stalled on memory, in percent.
    /// `None` where the kernel has no PSI (macOS, or Linux without CONFIG_PSI).
    pub fn memory_some_avg10(&self) -> Option<f64> {
        match self {
            PressureSource::Os => std::fs::read_to_string("/proc/pressure/memory")
                .ok()
                .as_deref()
                .and_then(parse_psi_some_avg10),
            PressureSource::File(p) => std::fs::read_to_string(p).ok()?.trim().parse().ok(),
        }
    }
}

fn parse_psi_some_avg10(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    line.split_whitespace()
        .find_map(|f| f.strip_prefix("avg10="))?
        .parse()
        .ok()
}

/// Bytes in a cgroup v2 file such as `memory.current` or `memory.peak`, in MB.
pub fn cgroup_mb(cgroup: &Path, file: &str) -> Option<u64> {
    let bytes: u64 = std::fs::read_to_string(cgroup.join(file))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(bytes / (1024 * 1024))
}

#[cfg(target_os = "linux")]
fn os_available_mb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

#[cfg(target_os = "macos")]
fn os_available_mb() -> Option<u64> {
    // Free + inactive + speculative + purgeable pages are what macOS can hand out without swapping.
    let out = Command::new("vm_stat").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let page: u64 = text
        .lines()
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |name: &str| -> u64 {
        text.lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split(':').nth(1))
            .and_then(|v| v.trim().trim_end_matches('.').parse().ok())
            .unwrap_or(0)
    };
    let free = pages("Pages free")
        + pages("Pages inactive")
        + pages("Pages speculative")
        + pages("Pages purgeable");
    Some(free * page / (1024 * 1024))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn os_available_mb() -> Option<u64> {
    None
}

/// Total memory in MB.
pub fn total_mb() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let (pages, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    (pages.max(0) as u64) * (size.max(0) as u64) / (1024 * 1024)
}

pub fn cpu_count() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
}

/// One `ps` snapshot: resident memory summed per process group.
///
/// A lease is its command's process group, so this is the same set the daemon kills on
/// release, including descendants whose parent already exited.
pub struct ProcessTable(HashMap<u32, u64>);

impl ProcessTable {
    pub fn snapshot() -> Self {
        let mut by_group = HashMap::new();
        if let Ok(out) = Command::new("ps").args(["-axo", "pgid=,rss="]).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut f = line.split_whitespace().map(|v| v.parse::<u64>().ok());
                if let (Some(Some(pgid)), Some(Some(rss_kb))) = (f.next(), f.next()) {
                    *by_group.entry(pgid as u32).or_default() += rss_kb;
                }
            }
        }
        Self(by_group)
    }

    /// Resident memory of process group `pgid`, in MB.
    pub fn group_rss_mb(&self, pgid: u32) -> u64 {
        self.0.get(&pgid).copied().unwrap_or(0) / 1024
    }
}

/// Sends `sig` to process group `pgid`.
pub fn kill_group(pgid: u32, sig: libc::c_int) {
    // SAFETY: killpg has no memory preconditions.
    unsafe { libc::killpg(pgid as libc::pid_t, sig) };
}

/// Free bytes on the filesystem holding `path`.
pub fn free_bytes(path: &Path) -> std::io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(st.f_bavail as u64 * st.f_frsize as u64)
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_psi_some_avg10() {
        let text = "some avg10=12.50 avg60=3.00 avg300=1.00 total=1\nfull avg10=1.00 avg60=0 avg300=0 total=1\n";
        assert_eq!(super::parse_psi_some_avg10(text), Some(12.5));
    }
}
