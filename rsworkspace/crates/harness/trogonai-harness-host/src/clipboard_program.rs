//! A [`Clipboard`] that copies by running the program the platform provides.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;

use crate::clipboard::{Clipboard, ClipboardError};
use crate::process::{Command, ProcessSpawn};
use crate::{OperatingSystem, Target};

mod constants;
pub use constants::FILE_COPY_DEADLINE;
use constants::{CLIPBOARD_IMAGE_SCRIPT, PASTEBOARD_SCRIPT};

/// Copies by handing the value to the clipboard program this platform ships.
pub struct ProgramClipboard {
    process: Arc<dyn ProcessSpawn>,
    operating_system: OperatingSystem,
}

impl ProgramClipboard {
    /// A clipboard reached through this operating system's program.
    #[must_use]
    pub fn new(process: Arc<dyn ProcessSpawn>, operating_system: OperatingSystem) -> Self {
        Self {
            process,
            operating_system,
        }
    }

    /// A clipboard for the platform underneath this build.
    #[must_use]
    pub fn for_current_target(process: Arc<dyn ProcessSpawn>) -> Self {
        Self::new(process, Target::current().operating_system())
    }

    /// Runs a prepared command and reads its exit as the whole answer.
    ///
    /// A program that could not be started and one that ran and refused are the same answer to
    /// the caller: there is a clipboard here and the value is not on it.
    async fn handed_over(&self, command: Command) -> Result<(), ClipboardError> {
        match self.process.run(command).await {
            Ok(output) if output.status.is_success() => Ok(()),
            Ok(_) | Err(_) => Err(ClipboardError::Failed),
        }
    }
}

#[async_trait]
impl Clipboard for ProgramClipboard {
    async fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        let Some(mut command) = copy_command(self.operating_system) else {
            return Err(ClipboardError::Unsupported);
        };
        command.stdin = Some(text.as_bytes().to_vec());
        self.handed_over(command).await
    }

    async fn copy_file(&self, path: &Path) -> Result<(), ClipboardError> {
        if self.operating_system != OperatingSystem::MacOs {
            return Err(ClipboardError::Unsupported);
        }
        // An argument vector is text, so a path that is not text cannot be named
        // to the program. The clipboard is there and the file did not reach it,
        // which is a refused copy rather than a missing clipboard.
        let named = path.to_str().ok_or(ClipboardError::Failed)?;
        self.handed_over(
            Command::new("osascript")
                .arg("-l")
                .arg("JavaScript")
                .arg("-e")
                .arg(PASTEBOARD_SCRIPT)
                .arg(named)
                .timeout(FILE_COPY_DEADLINE),
        )
        .await
    }

    async fn image(&self) -> Result<Option<Vec<u8>>, ClipboardError> {
        if self.operating_system != OperatingSystem::MacOs {
            return Err(ClipboardError::Unsupported);
        }
        let asked = Command::new("osascript")
            .arg("-e")
            .arg(CLIPBOARD_IMAGE_SCRIPT)
            .timeout(FILE_COPY_DEADLINE);
        let Ok(output) = self.process.run(asked).await else {
            return Err(ClipboardError::Failed);
        };
        if !output.status.is_success() {
            return Ok(None);
        }
        Ok(decode_pasteboard_png(&output.stdout))
    }
}

/// The bytes inside the `«data PNGf...»` record `osascript` prints.
///
/// Anything else on the output is a clipboard holding something that is not a
/// picture, which is not an image rather than a failure.
fn decode_pasteboard_png(stdout: &[u8]) -> Option<Vec<u8>> {
    let printed = str::from_utf8(stdout).ok()?.trim();
    let body = printed.strip_prefix("«data PNGf")?.strip_suffix('»')?.trim();
    if body.len() % 2 != 0 || body.is_empty() {
        return None;
    }
    trogonai_harness_types::hex::decode(body)
}

/// The program this platform copies text with, where there is one.
///
/// The text travels on the program's input rather than in its argument vector, so text holding
/// a quote, a semicolon or a newline is a value being copied and never a second command.
fn copy_command(operating_system: OperatingSystem) -> Option<Command> {
    match operating_system {
        OperatingSystem::MacOs => Some(Command::new("pbcopy")),
        OperatingSystem::Linux => Some(Command::new("xclip").arg("-selection").arg("clipboard")),
        OperatingSystem::Windows | OperatingSystem::Wasi | OperatingSystem::Other => None,
    }
}

#[cfg(test)]
mod tests;
