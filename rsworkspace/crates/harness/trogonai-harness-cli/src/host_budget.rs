//! This process's lease from the host budget daemon (ADR#0102).
//!
//! The harness runs wasm inside itself, so no build lease counts that work. While it
//! runs, the process holds one memory-only lease for itself: the daemon measures this process,
//! reserves the rest of the declared memory against new builds, and gives the lease
//! back when the connection closes, which the kernel does when the process exits. If
//! the daemon restarts, the process holds the lease again from the new one.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use constants::{RECONNECT_POLL, RECONNECT_TIMEOUT, REPLY_TIMEOUT};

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

/// Set once this process holds its lease; there is one per process.
static HELD: AtomicBool = AtomicBool::new(false);

/// Asks the daemon on `socket` for a lease of `mem_mb` for this process, labeled with
/// `cwd`, and keeps it until the process exits. Returns whether the daemon granted it;
/// with no daemon of this user's to reach, the process runs unmanaged. If the daemon
/// restarts, a thread holds the lease again from the new one.
pub fn hold(socket: &Path, mem_mb: u64, cwd: &Path) -> bool {
    // A socket another user made cannot speak for this user's budget.
    let owned = std::fs::metadata(socket).is_ok_and(|m| m.uid() == rustix::process::getuid().as_raw());
    if !owned || HELD.swap(true, Ordering::SeqCst) {
        return false;
    }
    let Some(stream) = request(socket, mem_mb, cwd) else {
        HELD.store(false, Ordering::SeqCst);
        return false;
    };
    let (socket, cwd) = (socket.to_owned(), cwd.to_owned());
    let kept = std::thread::Builder::new()
        .name("host-budget-lease".into())
        .spawn(move || keep(stream, &socket, mem_mb, &cwd));
    kept.is_ok()
}

/// One lease from the daemon on `socket`: the connection that carries it.
fn request(socket: &Path, mem_mb: u64, cwd: &Path) -> Option<UnixStream> {
    let mut stream = UnixStream::connect(socket).ok()?;
    // A daemon that does not answer must not hold up the harness.
    stream.set_read_timeout(Some(REPLY_TIMEOUT)).ok()?;
    let request = HoldRequest {
        op: "hold",
        // Memory only: an idle harness must not keep a build slot.
        cpu: 0,
        mem_mb,
        key: None,
        cwd,
        label: "harness",
    };
    writeln!(stream, "{}", serde_json::to_string(&request).ok()?).ok()?;
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply).ok()?;
    let granted = serde_json::from_str::<serde_json::Value>(&reply).is_ok_and(|v| v["event"] == "granted");
    granted.then_some(stream)
}

/// Keeps the connection open for the life of the process. When the daemon closes it,
/// the lease is asked for again from the daemon that replaces it.
fn keep(mut stream: UnixStream, socket: &Path, mem_mb: u64, cwd: &Path) {
    loop {
        // The daemon sends nothing more: a read returns only once it went away.
        if stream.set_read_timeout(None).is_err() || std::io::copy(&mut stream, &mut std::io::sink()).is_err() {
            return;
        }
        let deadline = Instant::now() + RECONNECT_TIMEOUT;
        stream = loop {
            if let Some(stream) = request(socket, mem_mb, cwd) {
                break stream;
            }
            if Instant::now() > deadline {
                return;
            }
            std::thread::sleep(RECONNECT_POLL);
        };
    }
}

mod constants;
#[cfg(test)]
mod tests;
