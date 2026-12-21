//! What a turn still owes the model after a Vision call, and how batches are sized.

use crate::catalog::{ImageIdError, validate_image_ids};

mod constants;
pub use constants::MAX_PROVIDER_IMAGES_PER_BATCH;

/// How this turn is showing images to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionRoute {
    /// The provider is being handed the image bytes.
    NativeImages,
    /// The provider is being handed ids only, and Vision does the looking.
    TextOnly,
}

/// Whether the turn is still waiting on a Vision call before it can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionGate {
    /// Images are pending and the turn owes a Vision call.
    VisionRequired,
    /// Nothing is pending.
    Unrestricted,
}

/// What the model did about the images it was told were pending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisionAttempt {
    /// The turn has not tried yet.
    Start,
    /// A Vision call settled these ids.
    Valid(Vec<usize>),
    /// The call could not be read.
    Malformed,
    /// The call named images this turn does not offer.
    Unauthorized,
    /// The call was cancelled.
    Cancelled,
}

/// What became of the pending set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingTransitionDisposition {
    /// Nothing settled and nothing was rejected.
    Unchanged,
    /// A Vision call settled at least one image.
    Settled,
    /// A call was made and could not be read.
    RejectedMalformed,
    /// A call named images this turn does not offer.
    RejectedUnauthorized,
    /// The call was cancelled.
    Cancelled,
    /// The route hands images to the provider directly, so nothing is pending.
    NotApplicable,
}

/// The pending set after an attempt, and what the attempt did to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingImageTransition {
    /// Images still owed a look.
    pub pending_ids: Vec<usize>,
    /// Whether the turn may answer yet.
    pub gate: VisionGate,
    /// What the attempt did.
    pub disposition: PendingTransitionDisposition,
}

/// Advances the pending set by one Vision attempt.
///
/// A rejected attempt leaves the set exactly as it was: a call the turn could
/// not read is not evidence that anything was looked at, so the gate stays
/// closed and the model is asked again.
///
/// # Errors
///
/// Returns [`ImageIdError`] when either the pending set or the settled set is
/// not a list of distinct catalog ids.
pub fn transition_pending_images(
    route: VisionRoute,
    pending_ids: &[usize],
    attempt: &VisionAttempt,
) -> Result<PendingImageTransition, ImageIdError> {
    if !pending_ids.is_empty() {
        validate_image_ids(pending_ids)?;
    }
    if route == VisionRoute::NativeImages {
        return Ok(PendingImageTransition {
            pending_ids: pending_ids.to_vec(),
            gate: VisionGate::Unrestricted,
            disposition: PendingTransitionDisposition::NotApplicable,
        });
    }

    let unchanged = |disposition| PendingImageTransition {
        pending_ids: pending_ids.to_vec(),
        gate: if pending_ids.is_empty() {
            VisionGate::Unrestricted
        } else {
            VisionGate::VisionRequired
        },
        disposition,
    };

    Ok(match attempt {
        VisionAttempt::Start => unchanged(PendingTransitionDisposition::Unchanged),
        VisionAttempt::Malformed => unchanged(PendingTransitionDisposition::RejectedMalformed),
        VisionAttempt::Unauthorized => unchanged(PendingTransitionDisposition::RejectedUnauthorized),
        VisionAttempt::Cancelled => unchanged(PendingTransitionDisposition::Cancelled),
        VisionAttempt::Valid(settled_ids) => {
            validate_image_ids(settled_ids)?;
            let remaining: Vec<usize> = pending_ids
                .iter()
                .copied()
                .filter(|pending| !settled_ids.contains(pending))
                .collect();
            PendingImageTransition {
                gate: if remaining.is_empty() {
                    VisionGate::Unrestricted
                } else {
                    VisionGate::VisionRequired
                },
                pending_ids: remaining,
                disposition: PendingTransitionDisposition::Settled,
            }
        }
    })
}

/// Walks a list of image ids in provider-sized batches.
#[derive(Debug, Clone)]
pub struct VisionBatchIterator<'ids> {
    image_ids: &'ids [usize],
}

impl<'ids> VisionBatchIterator<'ids> {
    /// Batches `image_ids` at [`MAX_PROVIDER_IMAGES_PER_BATCH`] apiece.
    #[must_use]
    pub const fn new(image_ids: &'ids [usize]) -> Self {
        Self { image_ids }
    }
}

impl<'ids> Iterator for VisionBatchIterator<'ids> {
    type Item = &'ids [usize];

    fn next(&mut self) -> Option<Self::Item> {
        if self.image_ids.is_empty() {
            return None;
        }
        let take = self.image_ids.len().min(MAX_PROVIDER_IMAGES_PER_BATCH);
        let (batch, rest) = self.image_ids.split_at(take);
        self.image_ids = rest;
        Some(batch)
    }
}

#[cfg(test)]
mod tests;
