//! The three things a person can do with an image at the prompt.
//!
//! `/image <path>` attaches a file, `/images` says what is waiting or clears
//! it, and a paste attaches whatever picture is on the clipboard. All three end
//! in the same place: a placeholder in the draft, an attachment in the pending
//! list, and an id that ties the two together for the rest of the session.

use trogonai_harness_host::Clipboard;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::admission::{CaptureAdmission, ImageAdmission, ImageSource, capture_image_attachment_for_admission};
use crate::badge::IMAGE_TOO_LARGE_NOTICE;
use crate::clipboard::{ClipboardImageError, load_clipboard_image};
use crate::placeholder::{ImagePlaceholderSpan, image_placeholder};
use crate::source::{ImageReader, ImageUnreadableError};
use crate::store::SnapshotFailureError;

mod constants;
use constants::{INPUT_FULL_NOTICE, TOPIC, TRIMMED};

/// How an attempt to put an image in the draft ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertImageResult {
    /// The placeholder is in the draft and the image is pending.
    Inserted,
    /// The image was turned away and the person has been told why.
    Rejected,
    /// The draft has no room left for a placeholder.
    InputFull,
}

/// Why an image could not be put in the draft at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageNotInsertedError {
    /// Every id has been handed out, so this image has nothing to be called.
    #[error("there are no image ids left to give")]
    NoIdsLeft,
    /// The capture reported success and recorded no snapshot, which leaves a
    /// clipboard image with no path anybody could read it back from.
    #[error("the capture recorded no snapshot to point the attachment at")]
    MissingSnapshot,
    /// The capture failed in a way nobody has words for.
    #[error(transparent)]
    Capture(#[from] SnapshotFailureError),
}

/// What putting an image in a draft needs from the thing holding the draft.
///
/// Every method takes `&self` because a command runs against a live composer
/// that other things are also holding; how it keeps its own state is its own
/// business.
pub trait ImageComposer: ImageAdmission {
    /// The most bytes the draft will hold.
    fn input_byte_limit(&self) -> usize;

    /// Whether `added` more bytes fit under `ceiling`.
    fn can_insert(&self, added: usize, ceiling: usize) -> bool;

    /// Where the caret is, as a byte offset into the draft.
    fn cursor(&self) -> usize;

    /// The id the next image will take, without taking it.
    fn peek_next_image_id(&self) -> Option<usize>;

    /// Takes the next image id.
    fn take_next_image_id(&self) -> Option<usize>;

    /// Forgets the column a vertical move was aiming for.
    fn reset_vertical_navigation(&self);

    /// Puts the placeholder in the draft at the caret and registers it as the
    /// token `span` describes.
    ///
    /// The two happen together because they have to: every token already in the
    /// draft moves by what this one inserted.
    fn insert_image_placeholder(&self, text: &str, span: ImagePlaceholderSpan);

    /// Ends the undo step this insertion belongs to.
    fn history_boundary(&self);

    /// The images waiting to go out with the next turn.
    fn pending_images(&self) -> Vec<ImageAttachment>;

    /// Adds one to that list.
    fn push_pending_image(&self, attachment: ImageAttachment);

    /// Lets go of all of them.
    fn clear_pending_images(&self);

    /// Asks for the footer to be drawn again.
    fn request_footer_render(&self);
}

/// Tells the person the draft had no room.
pub async fn write_input_full_notice(app: &dyn ImageComposer) {
    app.write_domain_notice(SemanticNotice::new(TOPIC, NoticeTone::Neutral, INPUT_FULL_NOTICE))
        .await;
}

/// Attaches the image at a path the person typed.
///
/// A path that names nothing usable is a line in the transcript rather than a
/// failure: the person mistyped, and the draft they were writing is still
/// theirs.
///
/// # Errors
///
/// Returns [`ImageNotInsertedError`] only for what nobody has words for.
pub async fn attach_path(
    app: &dyn ImageComposer,
    reader: &ImageReader,
    root: &WorkspaceRoot,
    path: &str,
) -> Result<(), ImageNotInsertedError> {
    let trimmed = path.trim_matches(TRIMMED);
    if trimmed.is_empty() {
        app.write_domain_notice(SemanticNotice::new("", NoticeTone::Error, "usage: /image <path>"))
            .await;
        return Ok(());
    }

    let image = match reader.load_user(root, trimmed).await {
        Ok(image) => image,
        Err(fault) => {
            say(app, NoticeTone::Error, unreadable_notice(&fault)).await;
            return Ok(());
        }
    };

    let named = image.path.clone();
    match insert_image_at_cursor(app, image, ImageSource::AtPath).await? {
        InsertImageResult::Inserted => {}
        InsertImageResult::Rejected => return Ok(()),
        InsertImageResult::InputFull => {
            write_input_full_notice(app).await;
            return Ok(());
        }
    }

    say(
        app,
        NoticeTone::Neutral,
        format!("attached image: {}", basename(&named)),
    )
    .await;
    Ok(())
}

/// Says what is waiting to go out, or lets go of it.
pub async fn manage_pending(app: &dyn ImageComposer, rest: &str) {
    if rest.trim_matches(TRIMMED) == "clear" {
        app.clear_pending_images();
        say(app, NoticeTone::Neutral, "cleared pending images").await;
        return;
    }

    let pending = app.pending_images();
    if pending.is_empty() {
        say(app, NoticeTone::Neutral, "no pending images").await;
        return;
    }

    let mut body = format!("{} pending", pending.len());
    for image in &pending {
        body.push_str(&format!("\n - {} ({})", basename(&image.path), image.media_type));
    }
    say(app, NoticeTone::Neutral, body).await;
}

/// Attaches whatever picture is on the clipboard.
///
/// A host with no pasteboard says nothing at all, because a paste that could
/// never work is not news.
///
/// # Errors
///
/// Returns [`ImageNotInsertedError`] only for what nobody has words for.
pub async fn attach_clipboard(app: &dyn ImageComposer, clipboard: &dyn Clipboard) -> Result<(), ImageNotInsertedError> {
    let pasted = match load_clipboard_image(clipboard).await {
        Ok(pasted) => pasted,
        Err(ClipboardImageError::Unsupported) => return Ok(()),
        Err(ClipboardImageError::NoImage) => {
            say(app, NoticeTone::Neutral, "no image found on clipboard").await;
            return Ok(());
        }
        Err(other) => {
            say(
                app,
                NoticeTone::Error,
                format!("failed to paste clipboard image: {}", other.label()),
            )
            .await;
            return Ok(());
        }
    };

    let bytes = pasted.bytes.clone();
    match insert_image_at_cursor(app, pasted.into_attachment(), ImageSource::Bytes(&bytes)).await? {
        InsertImageResult::Inserted => app.request_footer_render(),
        InsertImageResult::Rejected => {}
        InsertImageResult::InputFull => write_input_full_notice(app).await,
    }
    Ok(())
}

/// Puts one image in the draft at the caret.
///
/// The id is taken only once the image is in: an image that never made it does
/// not spend an id, so the next one the person attaches gets the number they
/// are expecting.
///
/// # Errors
///
/// Returns [`ImageNotInsertedError`] for a capture failure the person cannot be told
/// about, and when there is no id left to give.
pub async fn insert_image_at_cursor(
    app: &dyn ImageComposer,
    image: ImageAttachment,
    source: ImageSource<'_>,
) -> Result<InsertImageResult, ImageNotInsertedError> {
    let mut attached = image;
    let id = app.peek_next_image_id().ok_or(ImageNotInsertedError::NoIdsLeft)?;
    if id.checked_add(1).is_none() {
        return Err(ImageNotInsertedError::NoIdsLeft);
    }
    attached.id = id;

    let placeholder = image_placeholder(id);
    if !app.can_insert(placeholder.len(), app.input_byte_limit()) {
        return Ok(InsertImageResult::InputFull);
    }

    if capture_image_attachment_for_admission(app, &mut attached, source).await? == CaptureAdmission::Rejected {
        return Ok(InsertImageResult::Rejected);
    }

    if matches!(source, ImageSource::Bytes(_)) {
        attached.path = attached
            .snapshot_path
            .clone()
            .ok_or(ImageNotInsertedError::MissingSnapshot)?;
    }

    let raw_start = app.cursor();
    app.reset_vertical_navigation();
    app.insert_image_placeholder(
        &placeholder,
        ImagePlaceholderSpan {
            start: raw_start,
            end: raw_start + placeholder.len(),
            id,
        },
    );

    debug_assert!(
        app.pending_images().last().is_none_or(|last| last.id < id),
        "the pending images are kept in the order their ids were handed out",
    );
    app.push_pending_image(attached);

    let committed = app.take_next_image_id();
    debug_assert_eq!(
        committed,
        Some(id),
        "the id put in the draft is the id the counter hands out next",
    );
    app.history_boundary();
    Ok(InsertImageResult::Inserted)
}

/// Writes one line to the person, about images.
async fn say(app: &dyn ImageComposer, tone: NoticeTone, body: impl Into<String>) {
    app.write_domain_notice(SemanticNotice::new(TOPIC, tone, body)).await;
}

/// What the person is told about a path that named nothing usable.
fn unreadable_notice(fault: &ImageUnreadableError) -> String {
    match fault {
        ImageUnreadableError::UnsupportedFormat => "unsupported image type".to_owned(),
        ImageUnreadableError::NotFound => "image file not found".to_owned(),
        ImageUnreadableError::TooLarge => IMAGE_TOO_LARGE_NOTICE.to_owned(),
        other => format!("failed to attach image: {}", other.label()),
    }
}

/// The last component of a path, which is what a person calls the file.
fn basename(path: &str) -> &str {
    path.rsplit('/').find(|part| !part.is_empty()).unwrap_or("")
}

#[cfg(test)]
mod tests;
