//! Reading a turn's images off disk before the turn is encoded.
//!
//! Past reading and verifying, this is also where a verified image meets the
//! destination provider's limits. A snapshot that fits goes out unchanged; one
//! that is too large but still decodes is downscaled, so the request is not
//! refused over a photo straight off a phone camera; one that will not decode
//! at all is dropped from what the message sends and the message is told so in
//! its own text, rather than failing the whole turn over one bad attachment.
//!
//! [`request_body`]: crate::request_body

use trogonai_harness_contracts::provider::{VerifiedAttachments, VerifiedImages};
use trogonai_harness_images::{
    CaptureBudget, MediaAdmission, ProviderImageLimits, SnapshotDirectory, SnapshotFailureError, VerifiedSnapshot,
    admit_for_provider,
};
use trogonai_harness_types::ImageAttachment;
use trogonai_harness_types::chat::Message;

/// Reads and verifies the images every message in `messages` carries, then
/// fits each one to `limits`.
///
/// A conversation whose messages carry no attachments resolves to
/// [`VerifiedImages::none`], which is what a turn with nothing to show sends.
/// An image that is too large for `limits` but still decodes is replaced with
/// a downscaled derivative; nothing is ever sent, or recorded on disk, past
/// the bytes [`SnapshotDirectory::load_verified`] already checked against the
/// attachment that named them. An image `limits` cannot admit at all is
/// dropped from the message's images and the message's own text is told why,
/// so the rest of the turn, including every other image, still goes out.
///
/// This is [`load_turn_images`], [`LoadedTurnImages::admit`] and
/// [`AdmittedTurnImages::apply_to`] run back to back on the caller's task. A
/// caller that cannot afford to decode and re-encode on the task it is
/// polled from runs the middle step elsewhere and calls the other two itself.
///
/// # Errors
pub async fn resolve_turn_images(
    snapshots: &SnapshotDirectory,
    messages: &mut [Message],
    budget: &CaptureBudget,
    limits: &ProviderImageLimits,
) -> Result<VerifiedImages, SnapshotFailureError> {
    let loaded = load_turn_images(snapshots, messages, budget).await?;
    Ok(loaded.admit(limits).apply_to(messages))
}

/// Reads and verifies the images every message in `messages` carries,
/// without fitting any of them to a provider yet.
///
/// `messages` is only read: nothing about a message changes until
/// [`AdmittedTurnImages::apply_to`] says what admission made of it, so a
/// read that fails partway leaves the conversation exactly as it was.
///
/// # Errors
///
/// Returns the [`SnapshotFailureError`] of the first image that could not be read.
pub async fn load_turn_images(
    snapshots: &SnapshotDirectory,
    messages: &[Message],
    budget: &CaptureBudget,
) -> Result<LoadedTurnImages, SnapshotFailureError> {
    let mut loaded = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let Message::User { images, .. } = message else {
            continue;
        };
        if images.is_empty() {
            continue;
        }
        let mut read = Vec::with_capacity(images.len());
        for image in images {
            let snapshot = snapshots.load_verified(image, budget).await?;
            read.push(LoadedImage {
                attachment: image.clone(),
                snapshot,
            });
        }
        loaded.push(LoadedMessageImages {
            message_index: index,
            images: read,
        });
    }
    Ok(LoadedTurnImages { messages: loaded })
}

/// A turn's images, read and verified, not yet fitted to a provider.
///
/// Owns everything it holds, so it can be handed to another thread for the
/// decoding [`Self::admit`] does.
#[derive(Debug)]
pub struct LoadedTurnImages {
    messages: Vec<LoadedMessageImages>,
}

#[derive(Debug)]
struct LoadedMessageImages {
    message_index: usize,
    images: Vec<LoadedImage>,
}

#[derive(Debug)]
struct LoadedImage {
    attachment: ImageAttachment,
    snapshot: VerifiedSnapshot,
}

impl LoadedTurnImages {
    /// Whether no message carried an image to read.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Fits every image to `limits`.
    ///
    /// This is the CPU-bound step: an image that does not fit is decoded,
    /// shrunk and re-encoded, possibly more than once.
    #[must_use]
    pub fn admit(self, limits: &ProviderImageLimits) -> AdmittedTurnImages {
        let messages = self
            .messages
            .into_iter()
            .map(|message| {
                let mut admitted = AdmittedMessageImages {
                    message_index: message.message_index,
                    attachments: Vec::with_capacity(message.images.len()),
                    verified: Vec::with_capacity(message.images.len()),
                    withheld: Vec::new(),
                };
                for LoadedImage { attachment, snapshot } in message.images {
                    match admit_for_provider(snapshot.bytes(), snapshot.media_type(), limits) {
                        MediaAdmission::FitsAsIs => {
                            admitted.verified.push(snapshot);
                            admitted.attachments.push(attachment);
                        }
                        MediaAdmission::Downscaled(_view, resized_bytes) => {
                            admitted
                                .verified
                                .push(VerifiedSnapshot::from_admitted(resized_bytes, snapshot.media_type()));
                            admitted.attachments.push(attachment);
                        }
                        MediaAdmission::Withheld(reason) => admitted.withheld.push(reason),
                    }
                }
                admitted
            })
            .collect();
        AdmittedTurnImages { messages }
    }
}

/// What admission made of a turn's images, not yet written back onto the
/// messages that carried them.
#[derive(Debug)]
pub struct AdmittedTurnImages {
    messages: Vec<AdmittedMessageImages>,
}

#[derive(Debug)]
struct AdmittedMessageImages {
    message_index: usize,
    attachments: Vec<ImageAttachment>,
    verified: Vec<VerifiedSnapshot>,
    withheld: Vec<&'static str>,
}

impl AdmittedTurnImages {
    /// Writes what admission decided back onto `messages`, the same
    /// conversation [`load_turn_images`] read, and returns the bytes each
    /// message now sends.
    ///
    /// A message index that no longer names a user prompt is skipped rather
    /// than attached to whatever moved into its place.
    #[must_use]
    pub fn apply_to(self, messages: &mut [Message]) -> VerifiedImages {
        let held = self.write_onto(messages);
        held.on(messages)
    }

    /// Writes what admission decided back onto `messages`, as
    /// [`Self::apply_to`] does, and returns the bytes by the attachment they
    /// show rather than by where the message sits, for a caller whose
    /// messages are laid out again before they are sent.
    #[must_use]
    pub fn write_onto(self, messages: &mut [Message]) -> VerifiedAttachments {
        let mut held = VerifiedAttachments::none();
        for admitted in self.messages {
            let Some(Message::User { images, content }) = messages.get_mut(admitted.message_index) else {
                continue;
            };
            for reason in admitted.withheld {
                content.push_str(&format!("\n\n[image withheld: {reason}]"));
            }
            // An image `limits` refused never reaches the encoder, so it
            // cannot stay in the message's own attachment list either: that
            // list is what `request_body` checks its resolved bytes against,
            // and a withheld image left in it would read as one nobody tried
            // to resolve at all, failing a turn that in fact sent everything
            // it still could.
            images.clone_from(&admitted.attachments);
            for (attachment, snapshot) in admitted.attachments.into_iter().zip(admitted.verified) {
                held.hold(attachment, snapshot);
            }
        }
        held
    }
}

#[cfg(test)]
mod tests;
