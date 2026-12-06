//! The turn's image catalog: what ids are legal, and which image an id names.

use trogonai_harness_types::ImageAttachment;

/// Why a list of requested image ids is not usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImageIdError {
    /// No ids were requested.
    #[error("no image ids were requested")]
    Empty,
    /// An id was zero, which no catalog entry ever has.
    #[error("image id 0 is not a catalog id")]
    Invalid,
    /// The same id was requested twice.
    #[error("the same image id was requested twice")]
    Duplicate,
}

/// Why requested ids could not be resolved against a catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResolveImagesError {
    /// The requested ids are not a usable list.
    #[error(transparent)]
    Ids(#[from] ImageIdError),
    /// The catalog is not ordered by ascending unique id.
    #[error("the image catalog is not ordered by ascending unique id")]
    InvalidCatalog,
    /// An id was requested that the catalog does not hold.
    #[error("an image id was requested that this turn does not offer")]
    Unauthorized,
}

impl ImageIdError {
    /// The name a trace records this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Empty => "EmptyImageIds",
            Self::Invalid => "InvalidImageId",
            Self::Duplicate => "DuplicateImageId",
        }
    }
}

impl ResolveImagesError {
    /// The name a trace records this by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ids(error) => error.label(),
            Self::InvalidCatalog => "InvalidImageCatalog",
            Self::Unauthorized => "UnauthorizedImageId",
        }
    }
}

/// Checks that requested ids are a non-empty list of distinct catalog ids.
///
/// # Errors
///
/// Returns [`ImageIdError`] naming the first thing wrong with the list.
pub fn validate_image_ids(image_ids: &[usize]) -> Result<(), ImageIdError> {
    if image_ids.is_empty() {
        return Err(ImageIdError::Empty);
    }
    for (index, &image_id) in image_ids.iter().enumerate() {
        if image_id == 0 {
            return Err(ImageIdError::Invalid);
        }
        if image_ids[..index].contains(&image_id) {
            return Err(ImageIdError::Duplicate);
        }
    }
    Ok(())
}

/// Reports whether a catalog is ordered by ascending, distinct id.
///
/// Equal ids are not sorted: a duplicate makes a lookup ambiguous, and the
/// binary search below would answer with whichever one it landed on.
#[must_use]
pub fn image_attachments_sorted_by_id(images: &[ImageAttachment]) -> bool {
    images.windows(2).all(|pair| pair[0].id < pair[1].id)
}

/// Finds `id` in a catalog known to satisfy [`image_attachments_sorted_by_id`].
#[must_use]
pub fn find_image_index_by_id_sorted(images: &[ImageAttachment], id: usize) -> Option<usize> {
    images.binary_search_by(|image| image.id.cmp(&id)).ok()
}

/// Finds `id` in a catalog in any order.
#[must_use]
pub fn find_image_index_by_id(images: &[ImageAttachment], id: usize) -> Option<usize> {
    images.iter().position(|image| image.id == id)
}

/// Borrows the catalog entries the requested ids name, in the order requested.
///
/// # Errors
///
/// Returns [`ResolveImagesError`] when the request is malformed, the catalog is
/// not ordered, or an id names an image this turn does not offer.
pub fn resolve_authorized_images<'catalog>(
    catalog: &'catalog [ImageAttachment],
    requested_ids: &[usize],
) -> Result<Vec<&'catalog ImageAttachment>, ResolveImagesError> {
    validate_image_ids(requested_ids)?;
    if !image_attachments_sorted_by_id(catalog) {
        return Err(ResolveImagesError::InvalidCatalog);
    }
    requested_ids
        .iter()
        .map(|&image_id| {
            find_image_index_by_id_sorted(catalog, image_id)
                .map(|index| &catalog[index])
                .ok_or(ResolveImagesError::Unauthorized)
        })
        .collect()
}

/// Where the id of the next image comes from.
///
/// Holding it as a value object is what keeps "the number of images so far" and "the id the
/// next one takes" from being the same untyped integer, and it is the one place the running-out
/// case has to be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageIdCounter {
    /// The id the next image takes, or `None` once there are none left.
    next: Option<usize>,
}

impl ImageIdCounter {
    /// A counter whose next image takes `next`.
    #[must_use]
    pub const fn starting_at(next: usize) -> Self {
        Self { next: Some(next) }
    }

    /// The id the next image will take, without taking it.
    #[must_use]
    pub const fn peek(self) -> Option<usize> {
        self.next
    }

    /// Takes the next id.
    ///
    /// Reports `None` once every id has been handed out, rather than handing
    /// the last one out twice.
    pub fn allocate(&mut self) -> Option<usize> {
        let id = self.next?;
        self.next = id.checked_add(1);
        Some(id)
    }
}

impl Default for ImageIdCounter {
    /// Ids start at one, the way an empty catalog reports them.
    fn default() -> Self {
        Self::starting_at(1)
    }
}

/// The highest id a catalog holds, and the id the next image would take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageIdBounds {
    /// Highest id present, or `None` for an empty catalog.
    pub maximum_id: Option<usize>,
    /// Id the next image takes. Ids start at one.
    pub next_id: usize,
}

/// Reads a catalog's id bounds.
///
/// # Errors
///
/// Returns [`ImageIdError::Invalid`] for an unassigned id, and `None` in place
/// of bounds is not how an empty catalog reports: it reports `next_id` of one.
/// A catalog whose highest id is [`usize::MAX`] has no next id and is refused.
pub fn calculate_next_image_id(images: &[ImageAttachment]) -> Result<ImageIdBounds, ImageIdBoundsError> {
    let mut maximum_id: Option<usize> = None;
    for image in images {
        if image.id == 0 {
            return Err(ImageIdBoundsError::Invalid);
        }
        if maximum_id.is_none_or(|current| image.id > current) {
            maximum_id = Some(image.id);
        }
    }
    match maximum_id {
        Some(value) => Ok(ImageIdBounds {
            maximum_id: Some(value),
            next_id: value.checked_add(1).ok_or(ImageIdBoundsError::Overflow)?,
        }),
        None => Ok(ImageIdBounds {
            maximum_id: None,
            next_id: 1,
        }),
    }
}

/// Why a catalog has no next id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImageIdBoundsError {
    /// An entry carried an unassigned id.
    #[error("an image in the catalog has no assigned id")]
    Invalid,
    /// The highest id is the largest one representable.
    #[error("the image catalog has no room for another id")]
    Overflow,
}

#[cfg(test)]
mod tests;
