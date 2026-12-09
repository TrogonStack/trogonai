//! This process's lease from the host budget daemon (ADR#0102).
//!
//! The harness runs wasm inside itself, so no build lease counts that work. While it
//! runs, the process holds one memory-only lease for itself: the daemon measures this process,
//! reserves the rest of the declared memory against new builds, and gives the lease
//! back when the connection closes, which the kernel does when the process exits.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

/// The daemon's `hold` request, as its protocol spells it.
#[derive(serde::Serialize)]
struct HoldRequest<'a> {
    op: &'static str,
    cpu: u32,
    mem_mb: u64,
    key: Option<&'a str>,
    cwd: &'a Path,
    label: &'static str,
}

/// The connection that carries the lease; it stays open for the life of the process.
static LEASE: OnceLock<UnixStream> = OnceLock::new();

/// Asks the daemon on `socket` for a lease of `mem_mb` for this process, labeled with
/// `cwd`, and keeps it until the process exits. Returns whether the daemon granted it;
/// with no daemon of this user's to reach, the process runs unmanaged.
pub fn hold(socket: &Path, mem_mb: u64, cwd: &Path) -> bool {
    // A socket another user made cannot speak for this user's budget.
    let owned = std::fs::metadata(socket).is_ok_and(|m| m.uid() == rustix::process::getuid().as_raw());
    if !owned || LEASE.get().is_some() {
        return false;
    }
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    // A daemon that does not answer must not hold up the harness's start.
    if stream.set_read_timeout(Some(Duration::from_secs(2))).is_err() {
        return false;
    }
    let request = HoldRequest {
        op: "hold",
        // Memory only: an idle harness must not keep a build slot.
        cpu: 0,
        mem_mb,
        key: None,
        cwd,
        label: "harness",
    };
    let Ok(request) = serde_json::to_string(&request) else {
        return false;
    };
    if writeln!(stream, "{request}").is_err() {
        return false;
    }
    let mut reply = String::new();
    if BufReader::new(&stream).read_line(&mut reply).is_err() {
        return false;
    }
    let granted = serde_json::from_str::<serde_json::Value>(&reply).is_ok_and(|v| v["event"] == "granted");
    granted && LEASE.set(stream).is_ok()
}

#[cfg(test)]
mod tests;
