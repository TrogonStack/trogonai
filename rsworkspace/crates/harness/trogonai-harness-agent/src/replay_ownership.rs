//! Who is responsible for a command's captured output while its call finishes.

use trogonai_harness_tooling::command_replay::Capture;

/// A call's captured command output, and whether anyone else took it over.
///
/// A value that is dropped without being settled leaves a spool file behind, which is why it
/// must be used.
#[must_use = "a capture nobody settles is left on disk"]
#[derive(Debug, Default)]
pub struct ReplayOwnership {
    capture: Option<Box<Capture>>,
    handed_over: bool,
}

impl ReplayOwnership {
    /// Takes responsibility for what a call captured, if it captured anything.
    pub const fn of(capture: Option<Box<Capture>>) -> Self {
        Self {
            capture,
            handed_over: false,
        }
    }

    /// The capture, for whoever is still finishing with it.
    pub fn capture(&mut self) -> Option<&mut Capture> {
        self.capture.as_deref_mut()
    }

    /// Says somebody else now owns the capture.
    pub const fn hand_over(&mut self) {
        self.handed_over = true;
    }

    /// Whether the capture has an owner other than this.
    pub const fn is_handed_over(&self) -> bool {
        self.handed_over || self.capture.is_none()
    }

    /// Deletes the capture unless somebody took it over.
    pub async fn settle(mut self) {
        if self.handed_over {
            return;
        }
        if let Some(capture) = self.capture.as_deref_mut() {
            capture.discard().await;
        }
    }
}

#[cfg(test)]
mod tests;
