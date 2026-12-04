//! Who is responsible for a turn's snapshot files, and when they are let go.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_images::{SnapshotDiscarder, discard_unreferenced_snapshots};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::history::SnapshotFileHold;

/// A hold on the snapshot files of one turn's images.
///
/// Dropping the last hold deletes the files, unless the turn was handed over
/// first. Nothing else is allowed to delete them, which is why every owner
/// holds one of these rather than a list of paths.
pub struct SnapshotFileOwnership {
    images: Vec<ImageAttachment>,
    transferred: AtomicBool,
    discarder: Arc<dyn SnapshotDiscarder + Send + Sync>,
}

impl SnapshotFileOwnership {
    /// Takes responsibility for `images`, to be let go of when nothing holds it.
    #[must_use]
    pub fn new(images: Vec<ImageAttachment>, discarder: Arc<dyn SnapshotDiscarder + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            images,
            transferred: AtomicBool::new(false),
            discarder,
        })
    }

    /// What is being held.
    #[must_use]
    pub fn images(&self) -> &[ImageAttachment] {
        &self.images
    }
}

impl fmt::Debug for SnapshotFileOwnership {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotFileOwnership")
            .field("images", &self.images.len())
            .field("transferred", &self.transferred.load(Ordering::SeqCst))
            .finish()
    }
}

impl SnapshotFileHold for SnapshotFileOwnership {
    fn transfer(&self) {
        self.transferred.store(true, Ordering::SeqCst);
    }
}

impl Drop for SnapshotFileOwnership {
    fn drop(&mut self) {
        if self.transferred.load(Ordering::SeqCst) {
            return;
        }
        discard_unreferenced_snapshots(self.discarder.as_ref(), &self.images, &[]);
    }
}

/// Where a turn's snapshot files stand while the turn is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotOwnershipPhase {
    Active,
    HandedOff,
    Preserved,
    #[expect(dead_code, reason = "Retained for the owning runtime integration.")]
    Discarded,
}

/// Where a turn's snapshot files stand while the turn is still running.
///
/// A turn that ends normally hands its files to the history. A turn that is
/// abandoned takes them with it. Between those, the files are held by this and
/// by nothing else, so an abandoned turn cannot leave them behind and a
/// finished turn cannot have them deleted out from under the history.
#[derive(Debug)]
pub struct ActivePromptSnapshotOwnership {
    hold: Option<Arc<SnapshotFileOwnership>>,
    phase: SnapshotOwnershipPhase,
}

impl ActivePromptSnapshotOwnership {
    /// Takes responsibility for what the turn in flight attached.
    #[must_use]
    pub fn new(images: Vec<ImageAttachment>, discarder: Arc<dyn SnapshotDiscarder + Send + Sync>) -> Self {
        let hold = (!images.is_empty()).then(|| SnapshotFileOwnership::new(images, discarder));
        Self {
            hold,
            phase: SnapshotOwnershipPhase::Active,
        }
    }

    /// Hands the files to whatever accepted the turn.
    ///
    /// Answers `None` when the turn attached nothing, or when it has already
    /// been handed off: a turn's files are handed over once.
    pub fn handoff(&mut self) -> Option<Arc<dyn SnapshotFileHold>> {
        if self.phase != SnapshotOwnershipPhase::Active {
            return None;
        }
        let hold = self.hold.clone()?;
        self.phase = SnapshotOwnershipPhase::HandedOff;
        Some(hold)
    }

    /// Keeps the snapshots alive after the turn ends without handing them off.
    ///
    /// A preserved turn still owns its files until something else accepts them.
    #[must_use]
    pub fn preserve(&mut self) -> bool {
        if self.hold.is_none() {
            return false;
        }
        match self.phase {
            SnapshotOwnershipPhase::Active => {
                if let Some(hold) = self.hold.take() {
                    hold.transfer();
                }
                self.phase = SnapshotOwnershipPhase::Preserved;
                true
            }
            SnapshotOwnershipPhase::HandedOff => {
                self.phase = SnapshotOwnershipPhase::Preserved;
                true
            }
            SnapshotOwnershipPhase::Preserved | SnapshotOwnershipPhase::Discarded => false,
        }
    }

    /// Whether the files were handed over or preserved.
    #[must_use]
    pub const fn is_handed_off(&self) -> bool {
        !matches!(self.phase, SnapshotOwnershipPhase::Active)
    }
}

#[cfg(test)]
mod tests;
