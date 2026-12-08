//! One GNU make jobserver for the whole host (make 4.4's `fifo:` form).
//!
//! Cargo, rustc (through Cargo) and ninja 1.13 take a token from the pool before
//! starting each extra job and give it back after, so concurrent builds share
//! `tokens` CPU slots dynamically instead of each holding a fixed share.
//!
//! Every client also runs one job without a token (the implicit slot). The daemon
//! takes one token out of the pool per running lease so the host total stays at
//! `tokens`; when none is free at grant time it records a debt and collects it as
//! soon as a token comes back.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

pub struct Pool {
    _dir: tempfile::TempDir,
    path: PathBuf,
    fifo: File,
    tokens: u32,
    /// Implicit slots granted without taking a token out of the pool yet.
    debt: u32,
    /// Tokens the daemon holds out of the pool for running leases.
    held: u32,
}

impl Pool {
    pub fn new(tokens: u32) -> anyhow::Result<Self> {
        let dir = tempfile::Builder::new().prefix("hb-jobserver-").tempdir()?;
        let path = dir.path().join("fifo");
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
        // SAFETY: `c` is a valid NUL-terminated path.
        if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // Read-write keeps the pipe open with no other client, and nonblocking lets the
        // daemon probe for a free token without stalling.
        let mut fifo = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)?;
        fifo.write_all(&vec![b'+'; tokens as usize])?;
        Ok(Self {
            _dir: dir,
            path,
            fifo,
            tokens,
            debt: 0,
            held: 0,
        })
    }

    /// `CARGO_MAKEFLAGS` for a client of this pool. Not `MAKEFLAGS`: make older than
    /// 4.4 (macOS ships 3.81) stops on the `fifo:` form.
    pub fn makeflags(&self) -> String {
        format!("-j --jobserver-auth=fifo:{}", self.path.display())
    }

    /// Tokens sitting in the pool right now. Linux only: macOS reports 0 bytes
    /// queued in a FIFO through FIONREAD.
    pub fn free(&self) -> Option<u32> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let mut n: libc::c_int = 0;
        let fd = std::os::fd::AsRawFd::as_raw_fd(&self.fifo);
        // SAFETY: FIONREAD writes one c_int.
        (unsafe { libc::ioctl(fd, libc::FIONREAD, &mut n) } == 0).then_some(n.max(0) as u32)
    }

    /// A lease started: take its implicit slot out of the pool.
    pub fn lease_started(&mut self) {
        self.debt += 1;
        self.collect();
    }

    /// A lease ended: put its implicit slot back.
    pub fn lease_ended(&mut self) {
        if self.debt > 0 {
            self.debt -= 1;
        } else if self.held > 0 {
            self.held -= 1;
            let _ = self.fifo.write_all(b"+");
        }
    }

    /// With no lease running every token belongs in the pool: drain it and put back
    /// exactly `tokens`, which restores any a killed build took with it.
    /// A drain that fails partway leaves the pool as it was: writing a full set over
    /// tokens still queued would mint extra jobs.
    pub fn refill(&mut self) {
        if drain(&mut self.fifo).is_err() {
            return;
        }
        self.debt = 0;
        self.held = 0;
        let _ = self.fifo.write_all(&vec![b'+'; self.tokens as usize]);
    }

    /// Takes tokens that came back since a grant could not get one.
    pub fn collect(&mut self) {
        let mut byte = [0u8];
        while self.debt > 0 {
            match self.fifo.read(&mut byte) {
                Ok(1) => {
                    self.debt -= 1;
                    self.held += 1;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                _ => break,
            }
        }
    }

    #[cfg(test)]
    pub fn debt(&self) -> u32 {
        self.debt
    }
}

/// Reads a nonblocking pipe until it is empty, retrying interrupted reads.
fn drain(r: &mut impl Read) -> std::io::Result<()> {
    let mut buf = [0u8; 64];
    loop {
        match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests;
