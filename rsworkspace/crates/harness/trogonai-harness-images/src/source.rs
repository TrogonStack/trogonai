//! Reading an image off the filesystem and describing it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::{FileSystem, FsError};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::{FileIdentity, FileKind};
use trogonai_harness_workspace::{PathResolver, PathScope, ResolveError, ResolveMode, WorkspaceRoot};

use crate::badge::MAX_IMAGE_BYTES;
use crate::path_token::{
    detect_media_type_from_bytes, is_whitespace, next_shell_token_end, normalize_path_input, split_image_path_token,
};
use crate::placeholder::{ImagePlaceholderSpan, image_placeholder};

mod constants;
use constants::{HEADER_BYTES, TRIMMED};

/// Why a path did not become an image attachment.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageUnreadableError {
    /// Nothing is at the path.
    #[error("no image is at that path")]
    NotFound,
    /// Something is there, but it is not a regular file.
    #[error("that path does not name a regular file")]
    NotRegularFile,
    /// The file is past the ceiling a provider will take.
    #[error("the image is larger than the limit a provider accepts")]
    TooLarge,
    /// The first bytes are not a format the runtime sends.
    #[error("that file is not an image format trogonai sends")]
    UnsupportedFormat,
    /// The input is not a shape a path can be spelled in.
    #[error("that is not a usable path")]
    InvalidPath,
    /// A `~` path was given and nothing says where home is.
    #[error("a ~ path needs a home directory to expand against")]
    HomeNotSet,
    /// A workspace-relative path resolved outside the workspace.
    #[error("that path is outside the workspace")]
    OutsideWorkspace,
    /// The host would not read it.
    #[error("the host refused to read it")]
    AccessDenied,
    /// Anything else the host reported.
    #[error("the host could not read it: {0}")]
    Unreadable(String),
}

impl ImageUnreadableError {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::NotFound => "FileNotFound",
            Self::NotRegularFile => "NotRegularFile",
            Self::TooLarge => "ImageTooLarge",
            Self::UnsupportedFormat => "UnsupportedImageType",
            Self::InvalidPath => "InvalidPath",
            Self::HomeNotSet => "HomeNotSet",
            Self::OutsideWorkspace => "PathOutsideWorkspace",
            Self::AccessDenied => "AccessDenied",
            Self::Unreadable(_) => "ImageUnreadable",
        }
    }

    /// Whether an inline mention carrying this fault is left as the words the
    /// person wrote rather than failing the whole submission.
    #[must_use]
    pub const fn is_only_a_mention(&self) -> bool {
        matches!(
            self,
            Self::NotFound | Self::NotRegularFile | Self::UnsupportedFormat | Self::InvalidPath | Self::HomeNotSet
        )
    }
}

impl From<FsError> for ImageUnreadableError {
    fn from(error: FsError) -> Self {
        match error {
            FsError::NotFound(_) => Self::NotFound,
            FsError::PermissionDenied(_) => Self::AccessDenied,
            FsError::WrongKind(_) => Self::NotRegularFile,
            other => Self::Unreadable(other.to_string()),
        }
    }
}

impl From<ResolveError> for ImageUnreadableError {
    fn from(error: ResolveError) -> Self {
        match error {
            ResolveError::Empty | ResolveError::InvalidPath { .. } => Self::InvalidPath,
            ResolveError::HomeNotSet => Self::HomeNotSet,
            ResolveError::PathOutsideWorkspace(_) => Self::OutsideWorkspace,
            ResolveError::Fs(failure) => failure.into(),
        }
    }
}

/// A regular file admitted as a source of image bytes.
///
/// The host seam has no descriptor to hand back, so this carries the identity instead and the
/// capture that uses it reads the identity again afterwards, refusing a source that was swapped
/// in between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisionRegularFile {
    /// Which file this is, as the host counts files.
    pub identity: FileIdentity,
    /// How many bytes it held when it was admitted.
    pub len: u64,
}

/// Everything an inline submission turned into.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExtractedInlineImages {
    /// The text with each promoted mention replaced by its placeholder.
    pub text: String,
    /// The images the mentions became, in the order they were promoted.
    pub images: Vec<ImageAttachment>,
    /// Where each placeholder sits in `text`.
    pub image_spans: Vec<ImagePlaceholderSpan>,
}

/// Reads images off the filesystem.
pub struct ImageReader {
    files: Arc<dyn FileSystem>,
    home: Option<PathBuf>,
}

impl ImageReader {
    /// A reader that goes through `files`.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>) -> Self {
        Self { files, home: None }
    }

    /// The filesystem this reader goes through.
    #[must_use]
    pub fn files(&self) -> &Arc<dyn FileSystem> {
        &self.files
    }

    /// The same reader, with a home directory for `~` to expand against.
    #[must_use]
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// Loads the image at a path the runtime produced itself.
    ///
    /// # Errors
    ///
    /// Returns [`ImageUnreadableError`] when nothing usable is there.
    pub async fn load(&self, path_input: &str) -> Result<ImageAttachment, ImageUnreadableError> {
        let normalized = normalize_path_input(path_input);
        let resolved = self.files.canonicalize(Path::new(&normalized)).await?;
        self.load_resolved(resolved).await
    }

    /// Loads the image a person named, resolved the way a person means it.
    ///
    /// # Errors
    ///
    /// Returns [`ImageUnreadableError`] when the path does not resolve or nothing
    /// usable is there.
    pub async fn load_user(
        &self,
        root: &WorkspaceRoot,
        path_input: &str,
    ) -> Result<ImageAttachment, ImageUnreadableError> {
        let normalized = normalize_path_input(path_input);
        let mut resolver = PathResolver::new(Arc::clone(&self.files));
        if let Some(home) = &self.home {
            resolver = resolver.with_home(home.clone());
        }
        let resolved = resolver
            .resolve(root, &normalized, ResolveMode::Existing, PathScope::WorkspaceOrExternal)
            .await?;
        self.load_resolved(resolved.into_path()).await
    }

    /// Describes the image at an already resolved path.
    ///
    /// # Errors
    ///
    /// Returns [`ImageUnreadableError`] when nothing usable is there.
    pub async fn load_resolved(&self, resolved: PathBuf) -> Result<ImageAttachment, ImageUnreadableError> {
        let header = self.read_image_header_bytes(&resolved).await?;
        let media_type = detect_media_type_from_bytes(&header).ok_or(ImageUnreadableError::UnsupportedFormat)?;
        Ok(ImageAttachment {
            id: 0,
            path: resolved.to_string_lossy().into_owned(),
            media_type: media_type.to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        })
    }

    /// The first bytes of the file, however few of them there are.
    ///
    /// # Errors
    ///
    /// Returns [`ImageUnreadableError`] when the path is not a regular file inside
    /// the ceiling.
    pub async fn read_image_header_bytes(&self, path: &Path) -> Result<Vec<u8>, ImageUnreadableError> {
        let metadata = self.files.metadata(path).await?;
        if !metadata.is_file {
            return Err(ImageUnreadableError::NotRegularFile);
        }
        if metadata.len > MAX_IMAGE_BYTES as u64 {
            return Err(ImageUnreadableError::TooLarge);
        }
        Ok(self.files.read_prefix(path, HEADER_BYTES).await?)
    }

    /// Admits a file as a Vision source without following a link to reach it.
    ///
    /// # Errors
    ///
    /// Returns [`ImageUnreadableError`] for a relative path, for anything that is
    /// not a regular file, and for whatever the host reports.
    pub async fn open_vision_regular_file(
        &self,
        canonical_path: &Path,
    ) -> Result<VisionRegularFile, ImageUnreadableError> {
        if !canonical_path.is_absolute() {
            return Err(ImageUnreadableError::InvalidPath);
        }
        let identity = self.files.entry_identity(canonical_path).await?;
        if identity.kind != FileKind::File {
            return Err(ImageUnreadableError::NotRegularFile);
        }
        let metadata = self.files.metadata(canonical_path).await?;
        if !metadata.is_file {
            return Err(ImageUnreadableError::NotRegularFile);
        }
        Ok(VisionRegularFile {
            identity,
            len: metadata.len,
        })
    }

    /// Promotes every mention of an image file in `text` to an attachment.
    ///
    /// A mention that names nothing readable stays the words the person wrote.
    /// Ids run from `first_image_id` in the order the mentions appear.
    ///
    /// # Errors
    ///
    /// Returns [`ImageUnreadableError`] only for a fault that is about the host
    /// rather than about the mention, and [`ImageUnreadableError::InvalidPath`] when
    /// there are more images than ids left to give them.
    pub async fn extract_inline_image_attachments(
        &self,
        root: &WorkspaceRoot,
        text: &str,
        first_image_id: usize,
    ) -> Result<ExtractedInlineImages, ImageUnreadableError> {
        let bytes = text.as_bytes();
        let mut output = String::new();
        let mut images: Vec<ImageAttachment> = Vec::new();
        let mut image_spans: Vec<ImagePlaceholderSpan> = Vec::new();

        let mut index = 0;
        loop {
            while index < bytes.len() && is_whitespace(bytes[index]) {
                index += 1;
            }
            if index >= bytes.len() {
                break;
            }
            let start = index;
            let end = next_shell_token_end(text, start);
            let raw = &text[start..end];
            index = end;

            let Some(token) = split_image_path_token(raw) else {
                append_token(&mut output, raw);
                continue;
            };
            let loaded = match self.load_user(root, token.path).await {
                Ok(image) => image,
                Err(failure) if failure.is_only_a_mention() => {
                    append_token(&mut output, raw);
                    continue;
                }
                Err(failure) => return Err(failure),
            };
            let id = first_image_id
                .checked_add(images.len())
                .ok_or(ImageUnreadableError::InvalidPath)?;
            images.push(ImageAttachment { id, ..loaded });
            let placeholder = image_placeholder(id);
            let placeholder_start = output.len() + usize::from(!output.is_empty());
            append_token(&mut output, &placeholder);
            image_spans.push(ImagePlaceholderSpan {
                start: placeholder_start,
                end: placeholder_start + placeholder.len(),
                id,
            });
            output.push_str(token.suffix);
        }

        Ok(ExtractedInlineImages {
            text: output.trim_matches(TRIMMED).to_owned(),
            images,
            image_spans,
        })
    }
}

/// Adds one token to the rewritten text, separated by a space from the last.
///
/// An empty token is not a token, which is what keeps a trailing separator off
/// the end of a mention that carried only punctuation.
fn append_token(output: &mut String, raw: &str) {
    if raw.is_empty() {
        return;
    }
    if !output.is_empty() {
        output.push(' ');
    }
    output.push_str(raw);
}

#[cfg(test)]
mod tests;
