//! Restoring an owned terminal before an aborting panic bypasses guards.

use std::sync::{Once, OnceLock};

use rustix::fd::OwnedFd;
use rustix::fs::{Mode, OFlags, fstat, open};
use rustix::process::{Pid, getpgrp};
use rustix::termios::{self, OptionalActions, Termios};

static INSTALL: Once = Once::new();
static SEQUENCE: OnceLock<&'static str> = OnceLock::new();
static TERMINAL: OnceLock<PanicTerminal> = OnceLock::new();

/// Restores the foreground terminal before delegating to the panic hook.
///
/// Pipes and terminals owned by another foreground group are left alone.
pub fn install_panic_terminal_restore(restore: &'static str) {
    let _ = SEQUENCE.set(restore);
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(terminal) = TERMINAL.get() {
                terminal.restore();
            }
            previous(info);
        }));
    });
}

pub(crate) fn register_raw_terminal(original: &Termios) {
    let Some(sequence) = SEQUENCE.get() else {
        return;
    };
    if TERMINAL.get().is_none()
        && let Some(terminal) = PanicTerminal::capture(sequence, original)
    {
        let _ = TERMINAL.set(terminal);
    }
}

struct PanicTerminal {
    terminal: OwnedFd,
    original: Termios,
    group: Pid,
    sequence: &'static str,
}

impl PanicTerminal {
    fn capture(sequence: &'static str, original: &Termios) -> Option<Self> {
        let input = std::io::stdin();
        let output = std::io::stdout();
        let group = getpgrp();
        if termios::tcgetpgrp(&input).ok()? != group || termios::tcgetpgrp(&output).ok()? != group {
            return None;
        }
        let input_device = fstat(&input).ok()?.st_rdev;
        if input_device != fstat(&output).ok()?.st_rdev {
            return None;
        }
        let name = termios::ttyname(&output, Vec::new()).ok()?;
        let terminal = open(
            &name,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .ok()?;
        if fstat(&terminal).ok()?.st_rdev != input_device || termios::tcgetpgrp(&terminal).ok()? != group {
            return None;
        }
        Some(Self {
            terminal,
            original: original.clone(),
            group,
            sequence,
        })
    }

    fn restore(&self) {
        if getpgrp() != self.group || termios::tcgetpgrp(&self.terminal).ok() != Some(self.group) {
            return;
        }
        let _ = termios::tcsetattr(&self.terminal, OptionalActions::Now, &self.original);
        let mut pending = self.sequence.as_bytes();
        while !pending.is_empty() {
            match rustix::io::write(&self.terminal, pending) {
                Ok(0) => break,
                Ok(written) => pending = &pending[written..],
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
        }
    }
}
