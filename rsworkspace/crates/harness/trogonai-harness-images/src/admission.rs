//! Letting an image into a turn, or telling the person why it did not get in.
//!
//! Capture is the moment an image stops being a path somebody typed and starts
//! being bytes the runtime owns. Some of the ways it can fail are worth saying out loud
//! and are not worth failing the whole submission over: too large, not found,
//! or not readable as the picture it claimed to be are three of those. Every
//! other failure is the caller's to deal with.

use async_trait::async_trait;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};

use crate::badge::{IMAGE_CORRUPT_NOTICE, IMAGE_MISSING_NOTICE, IMAGE_TOO_LARGE_NOTICE};
use crate::store::SnapshotFailureError;

mod constants;
use constants::TOPIC;

/// Where the bytes of an image being admitted come from.
///
/// Here the clipboard hands over the picture itself, so what differs between the two is not how
/// long the source lives but whether there is a file at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSource<'bytes> {
    /// The file at the attachment's own path, which stays where it is.
    AtPath,
    /// Bytes already in hand, with no file anywhere behind them.
    Bytes(&'bytes [u8]),
}

/// Whether an image made it into the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureAdmission {
    /// The bytes are the runtime's now.
    Captured,
    /// The image was turned away and the person has been told why.
    Rejected,
    /// One or more images in a batch were turned away and the person has
    /// been told why; the rest of the batch and the turn it belongs to still
    /// go out.
    PartiallyWithheld,
}

/// What a submission needs from whatever is holding the turn together.
#[async_trait]
pub trait ImageAdmission: Send + Sync {
    /// Takes the snapshot that makes an image part of the turn.
    ///
    /// # Errors
    ///
    /// Returns whatever stopped the capture.
    async fn capture_image_attachment(
        &self,
        attachment: &mut ImageAttachment,
        source: ImageSource<'_>,
    ) -> Result<(), SnapshotFailureError>;

    /// Lets go of snapshots taken for a submission that is not going out.
    async fn discard_image_snapshots(&self, attachments: &mut [ImageAttachment]);

    /// Says something to the person about their images.
    async fn write_domain_notice(&self, notice: SemanticNotice);
}

/// What the person is told about a capture that failed, when anything is.
///
/// A failure with nothing to say here is not a rejection: it goes back to the
/// caller as an error, because nobody has decided it is survivable.
#[must_use]
pub fn capture_rejection_notice(failure: &SnapshotFailureError) -> Option<&'static str> {
    match failure {
        SnapshotFailureError::TooLarge => Some(IMAGE_TOO_LARGE_NOTICE),
        SnapshotFailureError::NotFound => Some(IMAGE_MISSING_NOTICE),
        SnapshotFailureError::UnsupportedFormat
        | SnapshotFailureError::Corrupt
        | SnapshotFailureError::FormatMismatch
        | SnapshotFailureError::TargetChanged => Some(IMAGE_CORRUPT_NOTICE),
        _ => None,
    }
}

/// Captures one image, turning a survivable failure into a notice.
///
/// # Errors
///
/// Returns the capture failure unchanged when it is not one the person can be
/// told about and asked to move on from.
pub async fn capture_image_attachment_for_admission(
    app: &dyn ImageAdmission,
    attachment: &mut ImageAttachment,
    source: ImageSource<'_>,
) -> Result<CaptureAdmission, SnapshotFailureError> {
    match app.capture_image_attachment(attachment, source).await {
        Ok(()) => Ok(CaptureAdmission::Captured),
        Err(failure) => {
            let Some(notice) = capture_rejection_notice(&failure) else {
                return Err(failure);
            };
            app.write_domain_notice(SemanticNotice::new(TOPIC, NoticeTone::Error, notice))
                .await;
            Ok(CaptureAdmission::Rejected)
        }
    }
}

/// Captures every image it can, withholding only the ones it cannot.
///
/// This is a request-scoped recovery, not an all-or-nothing gate: an image
/// turned away is removed from `attachments` and the person is told why, but
/// the rest of the submission, images and text alike, still goes out. Only a
/// failure nobody has words for aborts the whole submission, and only then
/// are the snapshots taken before it let go of.
///
/// # Errors
///
/// Returns whatever stopped the image that failed in a way nobody has words
/// for, after the snapshots taken before it have been let go of.
pub async fn capture_image_attachments_for_admission(
    app: &dyn ImageAdmission,
    attachments: &mut Vec<ImageAttachment>,
) -> Result<CaptureAdmission, SnapshotFailureError> {
    let mut captured = 0usize;
    let mut withheld = Vec::new();
    let mut index = 0usize;
    while index < attachments.len() {
        let outcome = capture_image_attachment_for_admission(app, &mut attachments[index], ImageSource::AtPath).await;
        match outcome {
            Ok(CaptureAdmission::Captured) => {
                captured += 1;
                index += 1;
            }
            Ok(CaptureAdmission::Rejected) => {
                withheld.push(attachments.remove(index));
            }
            Ok(CaptureAdmission::PartiallyWithheld) => {
                unreachable!("a single image's admission never withholds a batch")
            }
            Err(failure) => {
                app.discard_image_snapshots(&mut attachments[..captured]).await;
                return Err(failure);
            }
        }
    }
    if withheld.is_empty() {
        Ok(CaptureAdmission::Captured)
    } else {
        Ok(CaptureAdmission::PartiallyWithheld)
    }
}

#[cfg(test)]
mod tests;
