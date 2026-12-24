//! What a Vision call is allowed to ask for.

use serde_json::Value;
use trogonai_harness_images::validate_image_ids;
use trogonai_harness_workspace::MAX_PATH_BYTES;

mod constants;
pub use constants::MAX_FOCUS_BYTES;
use constants::TRIMMED;

/// Why a Vision request is not one this turn can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VisionRequestError {
    /// The arguments are not JSON.
    #[error("the vision arguments are not json")]
    InvalidVisionJson,
    /// The arguments are JSON but not a Vision request.
    #[error("the vision arguments are not a vision request")]
    InvalidVisionRequest,
    /// An empty list of image ids was given.
    #[error("no image ids were requested")]
    EmptyImageIds,
    /// An image id was not a positive integer, or was repeated.
    #[error("an image id is not a catalog id")]
    InvalidImageId,
    /// The same image id was requested twice.
    #[error("the same image id was requested twice")]
    DuplicateImageId,
    /// An empty list of paths was given.
    #[error("no paths were requested")]
    EmptyPaths,
    /// A path was not a usable path.
    #[error("a requested path is not a usable path")]
    InvalidImagePath,
    /// The same path was requested twice.
    #[error("the same path was requested twice")]
    DuplicateImagePath,
    /// The focus was blank.
    #[error("the focus is empty")]
    EmptyFocus,
    /// The focus was longer than [`MAX_FOCUS_BYTES`].
    #[error("the focus is longer than {MAX_FOCUS_BYTES} bytes")]
    FocusTooLong,
}

impl VisionRequestError {
    /// Safe guidance that does not repeat model-supplied paths or focus text.
    #[must_use]
    pub const fn correction(self) -> &'static str {
        match self {
            Self::InvalidVisionJson | Self::InvalidVisionRequest => {
                "Send focus and exactly one of paths or image_ids, each a list."
            }
            Self::EmptyImageIds | Self::EmptyPaths => "List at least one image.",
            Self::InvalidImageId => "Image ids are positive integers.",
            Self::DuplicateImageId | Self::DuplicateImagePath => "List each image once.",
            Self::InvalidImagePath => "Each path must be a non-empty file path.",
            Self::EmptyFocus => "Say what to look for in focus.",
            Self::FocusTooLong => "Shorten focus.",
        }
    }

    /// The name the model is told the request was rejected by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InvalidVisionJson => "InvalidVisionJson",
            Self::InvalidVisionRequest => "InvalidVisionRequest",
            Self::EmptyImageIds => "EmptyImageIds",
            Self::InvalidImageId => "InvalidImageId",
            Self::DuplicateImageId => "DuplicateImageId",
            Self::EmptyPaths => "EmptyPaths",
            Self::InvalidImagePath => "InvalidImagePath",
            Self::DuplicateImagePath => "DuplicateImagePath",
            Self::EmptyFocus => "EmptyFocus",
            Self::FocusTooLong => "FocusTooLong",
        }
    }
}

impl From<trogonai_harness_images::ImageIdError> for VisionRequestError {
    fn from(error: trogonai_harness_images::ImageIdError) -> Self {
        match error {
            trogonai_harness_images::ImageIdError::Empty => Self::EmptyImageIds,
            trogonai_harness_images::ImageIdError::Invalid => Self::InvalidImageId,
            trogonai_harness_images::ImageIdError::Duplicate => Self::DuplicateImageId,
        }
    }
}

/// Which images a request names, and how it names them.
///
/// The two ways are exclusive by construction because they are not equally
/// trusted: ids come from a catalog this turn built, paths come from the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisionSource {
    /// Catalog ids, already known to this turn.
    ImageIds(Vec<usize>),
    /// Paths the model asked for, not yet resolved.
    Paths(Vec<String>),
}

/// A parsed Vision call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisionRequest {
    /// Which images to look at.
    pub source: VisionSource,
    /// What to look for.
    pub focus: String,
}

impl VisionRequest {
    /// The catalog ids this request names, if it names ids.
    #[must_use]
    pub fn image_ids(&self) -> Option<&[usize]> {
        match &self.source {
            VisionSource::ImageIds(ids) => Some(ids),
            VisionSource::Paths(_) => None,
        }
    }

    /// The paths this request names, if it names paths.
    #[must_use]
    pub fn paths(&self) -> Option<&[String]> {
        match &self.source {
            VisionSource::ImageIds(_) => None,
            VisionSource::Paths(paths) => Some(paths),
        }
    }
}

/// Reads a Vision call's arguments.
///
/// The object must hold a focus and exactly one meaningful source:
/// `image_ids` or `paths`. An unused null or empty array is ignored.
/// Naming both meaningful sources is refused rather than resolved,
/// because the two carry different authority and there is no way to tell which
/// one the caller meant.
///
/// # Errors
///
/// Returns [`VisionRequestError`] naming the first thing wrong with the call.
pub fn parse_vision_request(json: &str) -> Result<VisionRequest, VisionRequestError> {
    let root: Value = serde_json::from_str(json).map_err(|_| VisionRequestError::InvalidVisionJson)?;
    let object = root.as_object().ok_or(VisionRequestError::InvalidVisionRequest)?;

    let mut image_ids_value = object.get("image_ids");
    let mut paths_value = object.get("paths");
    let mut unused_sources = 0;
    if let (Some(ids), Some(paths)) = (image_ids_value, paths_value) {
        if unused_source(ids) {
            image_ids_value = None;
            unused_sources = 1;
        } else if unused_source(paths) {
            paths_value = None;
            unused_sources = 1;
        }
    }
    if object.len() - unused_sources != 2 || image_ids_value.is_none() == paths_value.is_none() {
        return Err(VisionRequestError::InvalidVisionRequest);
    }

    let source = match (image_ids_value, paths_value) {
        (Some(value), _) => parse_image_id_source(value)?,
        (None, Some(value)) => parse_path_source(value)?,
        (None, None) => return Err(VisionRequestError::InvalidVisionRequest),
    };

    let focus = object
        .get("focus")
        .and_then(Value::as_str)
        .ok_or(VisionRequestError::InvalidVisionRequest)?;
    if focus.trim_matches(TRIMMED).is_empty() {
        return Err(VisionRequestError::EmptyFocus);
    }
    if focus.len() > MAX_FOCUS_BYTES {
        return Err(VisionRequestError::FocusTooLong);
    }

    Ok(VisionRequest {
        source,
        focus: focus.to_owned(),
    })
}

fn unused_source(value: &Value) -> bool {
    value.is_null() || value.as_array().is_some_and(Vec::is_empty)
}

fn parse_image_id_source(value: &Value) -> Result<VisionSource, VisionRequestError> {
    let items = value.as_array().ok_or(VisionRequestError::InvalidVisionRequest)?;
    if items.is_empty() {
        return Err(VisionRequestError::EmptyImageIds);
    }
    let image_ids = items
        .iter()
        .map(|item| parse_image_id(item).map_err(VisionRequestError::from))
        .collect::<Result<Vec<_>, _>>()?;
    validate_image_ids(&image_ids)?;
    Ok(VisionSource::ImageIds(image_ids))
}

fn parse_path_source(value: &Value) -> Result<VisionSource, VisionRequestError> {
    let items = value.as_array().ok_or(VisionRequestError::InvalidVisionRequest)?;
    if items.is_empty() {
        return Err(VisionRequestError::EmptyPaths);
    }
    let mut paths: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let path = item.as_str().ok_or(VisionRequestError::InvalidImagePath)?;
        if path.trim_matches(TRIMMED).is_empty() || path.len() > MAX_PATH_BYTES {
            return Err(VisionRequestError::InvalidImagePath);
        }
        if paths.iter().any(|previous| previous == path) {
            return Err(VisionRequestError::DuplicateImagePath);
        }
        paths.push(path.to_owned());
    }
    Ok(VisionSource::Paths(paths))
}

/// Reads one catalog id out of a JSON value.
///
/// Shared with the result contract, which reads back the same ids it sent and
/// has to hold them to the same rule: a catalog id is a positive integer, and
/// anything else is a provider answering about an image nobody asked for.
///
/// # Errors
///
/// Returns [`ImageIdNotPositive`] when the value is not a positive integer.
pub fn parse_image_id(value: &Value) -> Result<usize, ImageIdNotPositive> {
    value
        .as_u64()
        .filter(|&id| id > 0)
        .and_then(|id| usize::try_from(id).ok())
        .ok_or(ImageIdNotPositive)
}

/// A JSON value stood where a positive catalog id was required.
#[derive(Debug)]
pub struct ImageIdNotPositive;

impl From<ImageIdNotPositive> for VisionRequestError {
    fn from(ImageIdNotPositive: ImageIdNotPositive) -> Self {
        Self::InvalidImageId
    }
}

#[cfg(test)]
mod tests;
