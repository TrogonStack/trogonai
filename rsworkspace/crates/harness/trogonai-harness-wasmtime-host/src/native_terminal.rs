//! Native terminal capability for the Preview 3 terminal world.

use std::sync::Mutex;
use std::time::Duration;

use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput};
use trogonai_harness_host::terminal_mode::{RawTerminalMode, TerminalMode};
use trogonai_harness_host::terminal_output::TerminalOutput;
use trogonai_harness_host::terminal_probe::{TerminalProbe, TerminalProbeError};
use trogonai_harness_host::terminal_window::{TerminalStream, TerminalWindow};
use trogonai_harness_host_native::terminal_input::NativeTerminalInput;
use trogonai_harness_host_native::terminal_mode::NativeTerminalMode;
use trogonai_harness_host_native::terminal_output::NativeTerminalOutput;
use trogonai_harness_host_native::terminal_title::{CLEAR_TITLE, terminal_title_sequence};
use trogonai_harness_host_native::terminal_window::NativeTerminalWindow;

use crate::NativeTerminalCapability;
use crate::core::trogonstack::trogonai::types;
use crate::terminal::trogonstack::trogonai::terminal_host;

/// Real terminal operations over this process's inherited standard streams.
#[derive(Default)]
pub struct NativeTerminal {
    raw: Mutex<Option<Box<dyn RawTerminalMode>>>,
}

impl NativeTerminal {
    /// Creates a native terminal capability in cooked mode.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl NativeTerminalCapability for NativeTerminal {
    fn size(&self) -> Result<types::TerminalSize, terminal_host::TerminalError> {
        let size = NativeTerminalWindow::new()
            .size(TerminalStream::StandardOutput)
            .map_err(|_| terminal_host::TerminalError::InvalidSize)?;
        Ok(types::TerminalSize {
            columns: size.cols(),
            rows: size.rows(),
        })
    }

    fn poll_input(
        &self,
        timeout_ms: Option<u32>,
    ) -> Result<terminal_host::InputReadiness, terminal_host::TerminalError> {
        let timeout = timeout_ms.map_or(PollTimeout::Forever, |millis| {
            if millis == 0 {
                PollTimeout::Immediate
            } else {
                PollTimeout::Until(Duration::from_millis(u64::from(millis)))
            }
        });
        let poll = NativeTerminalInput::new()
            .poll_input(timeout)
            .map_err(|_| terminal_host::TerminalError::Failed)?;
        if poll.is_closed() {
            Ok(terminal_host::InputReadiness::HungUp)
        } else if poll.is_readable() {
            Ok(terminal_host::InputReadiness::Readable)
        } else {
            Ok(terminal_host::InputReadiness::TimedOut)
        }
    }

    fn set_title(&self, title: String) -> Result<(), terminal_host::TerminalError> {
        NativeTerminalOutput::new()
            .write_all(&title_sequence(&title))
            .map_err(|_| terminal_host::TerminalError::Failed)
    }

    fn set_raw_mode(&self, enabled: bool) -> Result<(), terminal_host::TerminalError> {
        let mut raw = self.raw.lock().map_err(|_| terminal_host::TerminalError::Failed)?;
        if enabled {
            if raw.is_none() {
                let mode = NativeTerminalMode::new();
                mode.ensure_interactive()
                    .map_err(|_| terminal_host::TerminalError::Unavailable)?;
                *raw = Some(mode.enter_raw().map_err(|_| terminal_host::TerminalError::Failed)?);
            }
        } else {
            raw.take();
        }
        Ok(())
    }

    fn cursor_position(&self) -> Result<terminal_host::Cursor, terminal_host::TerminalError> {
        let position = NativeTerminalMode::new().query_cursor_position().map_err(probe_error)?;
        Ok(terminal_host::Cursor {
            row: position.row(),
            column: position.col(),
        })
    }

    fn query_background(&self) -> Result<terminal_host::Background, terminal_host::TerminalError> {
        let background = NativeTerminalMode::new().query_background().map_err(probe_error)?;
        Ok(terminal_host::Background {
            light: background.light,
            color: terminal_host::Rgb {
                red: background.rgb.red,
                green: background.rgb.green,
                blue: background.rgb.blue,
            },
        })
    }
}

/// The bytes one `set-title` call puts on the terminal.
///
/// An empty title is the guest's `clear`: the terminal gets its own title
/// back, as on the native path, rather than a bare `trogonai ` prefix.
fn title_sequence(title: &str) -> Vec<u8> {
    if title.is_empty() {
        CLEAR_TITLE.to_vec()
    } else {
        terminal_title_sequence(title)
    }
}

fn probe_error(error: TerminalProbeError) -> terminal_host::TerminalError {
    match error {
        TerminalProbeError::Unsupported => terminal_host::TerminalError::Unavailable,
        TerminalProbeError::TimedOut => terminal_host::TerminalError::TimedOut,
        TerminalProbeError::InvalidResponse | TerminalProbeError::Failed(_) => terminal_host::TerminalError::Failed,
    }
}

#[cfg(test)]
mod tests;
