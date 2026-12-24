//! Restoring the terminal when trogonai is stopped by SIGTERM or SIGHUP.

use std::io::Write;
use std::thread::{self, JoinHandle};

use signal_hook::consts::signal::{SIGHUP, SIGTERM};
use signal_hook::iterator::{Handle, Signals};
use signal_hook::low_level;
use trogonai_harness_host::abnormal_exit::{AbnormalExitError, AbnormalExitHandlers};

/// Installs SIGTERM/SIGHUP handlers that restore the terminal before dying.
#[derive(Debug, Default)]
pub struct NativeAbnormalExitHandlers {
    close: Option<Handle>,
    thread: Option<JoinHandle<()>>,
}

impl NativeAbnormalExitHandlers {
    /// Handlers for this process's own terminal.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl AbnormalExitHandlers for NativeAbnormalExitHandlers {
    fn install(&mut self, restore: &'static str) -> Result<(), AbnormalExitError> {
        if self.thread.is_some() {
            return Ok(());
        }
        let mut signals =
            Signals::new([SIGTERM, SIGHUP]).map_err(|error| AbnormalExitError::Failed(error.to_string()))?;
        let close = signals.handle();
        let restore = restore.to_owned();
        let thread = thread::spawn(move || {
            // Only the first signal matters: restoring the terminal and then
            // re-raising the default handler ends the process. `uninstall`
            // closes the handle instead, which ends the iterator with `None`.
            if let Some(signal) = signals.forever().next() {
                let _ = write_restore(&restore);
                let _ = low_level::emulate_default_handler(signal);
            }
        });
        self.close = Some(close);
        self.thread = Some(thread);
        Ok(())
    }

    fn uninstall(&mut self) -> Result<(), AbnormalExitError> {
        if let Some(close) = self.close.take() {
            close.close();
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| AbnormalExitError::Failed("abnormal-exit thread panicked".to_owned()))?;
        }
        Ok(())
    }
}

fn write_restore(restore: &str) -> Result<(), AbnormalExitError> {
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(restore.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|error| AbnormalExitError::Failed(error.to_string()))
}

#[cfg(test)]
mod tests;
