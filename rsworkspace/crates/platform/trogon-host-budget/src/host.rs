//! What the operating system says about memory, processes and disk.

use std::collections::HashMap;
use std::os::unix::ffi::OsStrExt as _;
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

/// Memory a cgroup has taken from what the host reports available, in MB: its
/// anonymous and shared memory from `memory.stat`. Its file cache is left out, since
/// the host already reports reclaimable file pages as available; `memory.current`
/// counts them, and a build writes a lot of them into its target dir.
pub fn cgroup_used_mb(cgroup: &Path) -> Option<u64> {
    let stat = std::fs::read_to_string(cgroup.join("memory.stat")).ok()?;
    let field = |key: &str| -> Option<u64> {
        stat.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))?
            .trim()
            .parse()
            .ok()
    };
    Some((field("anon")? + field("shmem").unwrap_or(0)) / (1024 * 1024))
}

/// Bytes in a cgroup v2 file such as `memory.peak`, in MB.
#[cfg(target_os = "linux")]
pub fn cgroup_mb(cgroup: &Path, file: &str) -> Option<u64> {
    let bytes: u64 = std::fs::read_to_string(cgroup.join(file)).ok()?.trim().parse().ok()?;
    Some(bytes / (1024 * 1024))
}

#[cfg(target_os = "linux")]
fn os_available_mb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    Some(proc_kb(&text, "MemAvailable:")? / 1024)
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
    let free = pages("Pages free") + pages("Pages inactive") + pages("Pages speculative") + pages("Pages purgeable");
    Some(free * page / (1024 * 1024))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn os_available_mb() -> Option<u64> {
    None
}

/// Total memory in MB.
pub fn total_mb() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    (pages.max(0) as u64) * (size.max(0) as u64) / (1024 * 1024)
}

pub fn cpu_count() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
}

/// The memory each of some process groups holds, from one `ps` listing.
///
/// A lease is its command's process group, so this is the same set the daemon kills on
/// release, including descendants whose parent already exited.
///
/// On Linux a process counts its anonymous resident memory (`RssAnon`). RSS counts a
/// shared library or file page once in every process that maps it, and the kernel
/// already reports reclaimable file pages as available, so summed RSS credits a lease
/// with memory the host still has. `RssAnon` still counts a page shared after `fork`
/// in each process, but builds `exec` at once, and reading `smaps_rollup` for exact
/// sharing walks every page table each tick. Elsewhere it counts the RSS `ps` reports,
/// which over-counts the same way.
pub struct ProcessTable(HashMap<u32, u64>);

impl ProcessTable {
    /// Reads the processes in `groups` only.
    pub fn snapshot(groups: &[u32]) -> Self {
        let mut by_group = HashMap::new();
        if let Ok(out) = Command::new("ps").args(["-axo", "pid=,pgid=,rss="]).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut f = line.split_whitespace().map(|v| v.parse::<u32>().ok());
                let (Some(Some(pid)), Some(Some(pgid)), Some(Some(rss_kb))) = (f.next(), f.next(), f.next()) else {
                    continue;
                };
                if groups.contains(&pgid) {
                    *by_group.entry(pgid).or_default() += resident_kb(pid, rss_kb.into());
                }
            }
        }
        Self(by_group)
    }

    /// Memory process group `pgid` holds, in MB.
    pub fn group_mb(&self, pgid: u32) -> u64 {
        self.0.get(&pgid).copied().unwrap_or(0) / 1024
    }
}

/// Memory process `pid` holds by itself, in MB, counted as [`ProcessTable`] counts it,
/// without listing every process on the host.
pub fn process_mb(pid: u32) -> u64 {
    let rss_kb = if cfg!(target_os = "linux") {
        0
    } else {
        Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .ok()
            .and_then(|out| String::from_utf8_lossy(&out.stdout).trim().parse().ok())
            .unwrap_or(0)
    };
    resident_kb(pid, rss_kb) / 1024
}

/// What a process holds, in KB: on Linux its anonymous resident memory, else `rss_kb`.
/// A Linux process that exited since `ps` listed it, or whose status cannot be read,
/// counts nothing: a lease credited too little only waits longer.
fn resident_kb(pid: u32, rss_kb: u64) -> u64 {
    if !cfg!(target_os = "linux") {
        return rss_kb;
    }
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|status| proc_kb(&status, "RssAnon:"))
        .unwrap_or(0)
}

/// The `key:  N kB` field of a `/proc` text such as `meminfo` or `<pid>/status`, in KB.
fn proc_kb(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix(key))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Sends `sig` to process group `pgid`.
pub fn kill_group(pgid: u32, sig: libc::c_int) {
    // SAFETY: killpg has no memory preconditions.
    unsafe { libc::killpg(pgid as libc::pid_t, sig) };
}

/// Free bytes on the filesystem holding `path`.
pub fn free_bytes(path: &Path) -> std::io::Result<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(st.f_bavail as u64 * st.f_frsize as u64)
}

#[cfg(test)]
mod tests;
