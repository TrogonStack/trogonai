//! The images a session's history authorizes a turn to look at.
//!
//! Changing a catalog never edits one. A replacement is built from the old one
//! and returned, and the old one is required to still describe the images the
//! change is being made against. A caller that raced another writer is told its
//! catalog is stale rather than quietly winning.

use trogonai_harness_types::ImageAttachment;
use trogonai_harness_types::history::HistoryTurn;

use crate::catalog::find_image_index_by_id_sorted;

/// Why a catalog could not be built or changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImageCatalogError {
    /// An attachment carried id zero, which no catalog entry ever has.
    #[error("image id 0 is not a catalog id")]
    InvalidImageId,
    /// Two attachments claimed the same id.
    #[error("the same image id appears twice")]
    DuplicateImageId,
    /// The catalog no longer describes the images the change assumed.
    #[error("the image catalog no longer describes the images it is being changed against")]
    StaleImageCatalog,
}

impl ImageCatalogError {
    /// The name a trace records this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InvalidImageId => "InvalidImageId",
            Self::DuplicateImageId => "DuplicateImageId",
            Self::StaleImageCatalog => "StaleImageCatalog",
        }
    }
}

/// Every image the conversation has attached, ordered by id.
///
/// Ids are non-zero and distinct, and the entries ascend by id. Nothing else
/// about a catalog is guaranteed, and nothing may assume it: an id is a name a
/// turn gave an image, not a position in this list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageCatalog(Vec<ImageAttachment>);

impl ImageCatalog {
    /// The catalog a whole history plus the turn being typed authorizes.
    ///
    /// # Errors
    ///
    /// Returns [`ImageCatalogError`] when an attachment carries id zero or two
    /// attachments claim the same id.
    pub fn collect(
        canonical_history: &[HistoryTurn],
        current_images: &[ImageAttachment],
    ) -> Result<Self, ImageCatalogError> {
        let attachments = canonical_history
            .iter()
            .flat_map(images_of)
            .chain(current_images)
            .cloned()
            .collect();
        Self::ordered(attachments)
    }

    /// The catalog that stands after the turn being typed changed its images.
    ///
    /// History keeps whatever it authorized. Only the attachments the turn
    /// itself contributed are exchanged, and each of them has to still be in
    /// this catalog, spelled exactly as it is here, or the caller is working
    /// from a catalog something else has already moved on from.
    ///
    /// # Errors
    ///
    /// Returns [`ImageCatalogError`] when an old attachment carries id zero,
    /// when two of them claim the same id, when one of them is not in this
    /// catalog or does not match what this catalog holds, or when the result
    /// would not be a catalog.
    pub fn replacing_current_images(
        &self,
        old_current_images: &[ImageAttachment],
        new_current_images: &[ImageAttachment],
    ) -> Result<Self, ImageCatalogError> {
        for (index, old_current) in old_current_images.iter().enumerate() {
            distinct_non_zero_id(&old_current_images[..index], old_current)?;
            let authorized = self
                .attachment_for_id(old_current.id)
                .ok_or(ImageCatalogError::StaleImageCatalog)?;
            if authorized != old_current {
                return Err(ImageCatalogError::StaleImageCatalog);
            }
        }

        let mut attachments: Vec<ImageAttachment> = self
            .0
            .iter()
            .filter(|attachment| !contains_id(old_current_images, attachment.id))
            .cloned()
            .collect();
        attachments.extend(new_current_images.iter().cloned());
        Self::ordered(attachments)
    }

    /// The catalog that stands once a finished turn is part of history.
    ///
    /// An id the turn attaches that this catalog already knows has to name the
    /// same image in both, because a caller that showed the model one image
    /// under that id must not have shown it another.
    ///
    /// # Errors
    ///
    /// Returns [`ImageCatalogError`] when the turn attaches id zero, attaches
    /// the same id twice, or re-uses an id this catalog spells differently.
    pub fn merging_history_turn(&self, turn: &HistoryTurn) -> Result<Self, ImageCatalogError> {
        let additions = images_of(turn);
        for (index, addition) in additions.iter().enumerate() {
            distinct_non_zero_id(&additions[..index], addition)?;
            if let Some(existing) = self.attachment_for_id(addition.id)
                && existing != addition
            {
                return Err(ImageCatalogError::StaleImageCatalog);
            }
        }

        let mut attachments = self.0.clone();
        attachments.extend(
            additions
                .iter()
                .filter(|addition| self.attachment_for_id(addition.id).is_none())
                .cloned(),
        );
        Self::ordered(attachments)
    }

    /// What the catalog holds, in id order.
    #[must_use]
    pub fn attachments(&self) -> &[ImageAttachment] {
        &self.0
    }

    /// The image an id names, if this catalog offers one.
    #[must_use]
    pub fn attachment_for_id(&self, id: usize) -> Option<&ImageAttachment> {
        find_image_index_by_id_sorted(&self.0, id).map(|index| &self.0[index])
    }

    /// How many images the catalog holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the conversation has attached anything at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The entries, for a caller that owns the catalog and wants them out.
    #[must_use]
    pub fn into_attachments(self) -> Vec<ImageAttachment> {
        self.0
    }

    /// The catalog these attachments make, once they are put in id order.
    fn ordered(mut attachments: Vec<ImageAttachment>) -> Result<Self, ImageCatalogError> {
        attachments.sort_by_key(|attachment| attachment.id);
        let mut previous_id: Option<usize> = None;
        for attachment in &attachments {
            if attachment.id == 0 {
                return Err(ImageCatalogError::InvalidImageId);
            }
            if previous_id == Some(attachment.id) {
                return Err(ImageCatalogError::DuplicateImageId);
            }
            previous_id = Some(attachment.id);
        }
        Ok(Self(attachments))
    }
}

/// Whether any turn of a history attached the image an id names.
#[must_use]
pub fn history_contains_image_id(history: &[HistoryTurn], id: usize) -> bool {
    history.iter().any(|turn| contains_id(images_of(turn), id))
}

/// The images a turn attached, and none for a turn that attached nothing.
fn images_of(turn: &HistoryTurn) -> &[ImageAttachment] {
    turn.user().map_or(&[], |user| user.images.as_slice())
}

/// Whether a list in any order holds the image an id names.
fn contains_id(attachments: &[ImageAttachment], id: usize) -> bool {
    attachments.iter().any(|attachment| attachment.id == id)
}

/// Checks that an attachment names an id nothing before it already claimed.
fn distinct_non_zero_id(prior: &[ImageAttachment], attachment: &ImageAttachment) -> Result<(), ImageCatalogError> {
    if attachment.id == 0 {
        return Err(ImageCatalogError::InvalidImageId);
    }
    if contains_id(prior, attachment.id) {
        return Err(ImageCatalogError::DuplicateImageId);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
