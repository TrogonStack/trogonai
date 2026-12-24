//! Copying an image out of the world and into a directory the runtime owns.
//!
//! A turn that sends an image sends the bytes that were there when the turn was
//! made, not the bytes that happen to be at the path when the request goes out.
//! Everything here exists for that gap: a snapshot is written under a temporary
//! name, hashed while it is written, and only then renamed to a name that
//! carries its digest, so a half-written snapshot never has a name anybody can
//! read.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use sha2::{Digest, Sha256};
use trogonai_harness_host::{
    Entropy, FsError, HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, Tracer, trace_log,
};
use trogonai_harness_types::chat::ImageAttachment;

use crate::badge::MAX_IMAGE_BYTES;
use crate::budget::{CaptureAbandonedError, CaptureBudget};
use crate::path_token::detect_media_type_from_bytes;
use crate::snapshot::{
    SNAPSHOT_DIGEST_HEX_LEN, SnapshotDiscarder, SnapshotRejectedError, VerifiedSnapshot, discard_unreferenced_snapshots,
};
use crate::source::{ImageReader, ImageUnreadableError};

mod constants;
use constants::{HEADER_BYTES, TEMP_DIRECTORY_ATTEMPTS, TRANSFER_BUFFER_BYTES};

/// Why a snapshot was not written, read, or let go of.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SnapshotFailureError {
    /// The capture ran out of the time or the permission it had.
    #[error(transparent)]
    Abandoned(#[from] CaptureAbandonedError),
    /// An image with no id has nowhere in the catalog to be, so it has no name
    /// a snapshot could be written under.
    #[error("an image without an id cannot be snapshotted")]
    InvalidImageId,
    /// The source, or the snapshot, is not a lone regular file.
    #[error("that is not a regular file")]
    NotRegularFile,
    /// The bytes are past the ceiling a provider will take.
    #[error("the image is larger than the limit a provider accepts")]
    TooLarge,
    /// The bytes are not a format the runtime sends.
    #[error("that is not an image format trogonai sends")]
    UnsupportedFormat,
    /// The file moved, or was replaced, between being admitted and being read.
    #[error("the image at that path is no longer the one that was admitted")]
    TargetChanged,
    /// A snapshot path names something outside the directory holding it.
    #[error("that snapshot path is not one this directory holds")]
    PathUnsafe,
    /// The image recorded no snapshot to read.
    #[error("the image recorded no snapshot")]
    MissingSnapshot,
    /// The recorded digest is not the length a sha256 is written with.
    #[error("the recorded digest is not a sha256")]
    InvalidDigest,
    /// The snapshot hashes to something other than what was recorded with it.
    #[error("the snapshot does not match the digest recorded with it")]
    Corrupt,
    /// The snapshot is a real image of a different format than was recorded.
    #[error("the snapshot is a different format than the image recorded")]
    FormatMismatch,
    /// Nothing is at the path.
    #[error("nothing is there")]
    NotFound,
    /// The path is not a shape a snapshot can be named by.
    #[error("that is not a usable path")]
    InvalidPath,
    /// Every name a new snapshot directory tried was already taken.
    #[error("no unused name was found for a snapshot directory")]
    DirectoryTaken,
    /// Anything else the host reported.
    #[error("the host refused: {0}")]
    Host(HostFailureError),
}

impl SnapshotFailureError {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Abandoned(abandoned) => abandoned.label(),
            Self::InvalidImageId => "InvalidImageId",
            Self::NotRegularFile => "NotRegularFile",
            Self::TooLarge => "ImageTooLarge",
            Self::UnsupportedFormat => "UnsupportedImageType",
            Self::TargetChanged => "ImageTargetChanged",
            Self::PathUnsafe => "ImageSnapshotPathUnsafe",
            Self::MissingSnapshot => "MissingImageSnapshot",
            Self::InvalidDigest => "InvalidImageSnapshotDigest",
            Self::Corrupt => "ImageSnapshotCorrupt",
            Self::FormatMismatch => "ImageSnapshotMediaTypeMismatch",
            Self::NotFound => "FileNotFound",
            Self::InvalidPath => "InvalidPath",
            Self::DirectoryTaken => "PathAlreadyExists",
            Self::Host(failure) => failure.name(),
        }
    }
}

impl From<HostFailureError> for SnapshotFailureError {
    fn from(failure: HostFailureError) -> Self {
        match failure {
            HostFailureError::NotFound => Self::NotFound,
            HostFailureError::Symlink | HostFailureError::WrongKind => Self::NotRegularFile,
            HostFailureError::TooLarge => Self::TooLarge,
            other => Self::Host(other),
        }
    }
}

impl From<SnapshotRejectedError> for SnapshotFailureError {
    fn from(rejected: SnapshotRejectedError) -> Self {
        match rejected {
            SnapshotRejectedError::NotRecorded => Self::MissingSnapshot,
            SnapshotRejectedError::UnreadableDigest => Self::InvalidDigest,
            SnapshotRejectedError::TooLarge => Self::TooLarge,
            SnapshotRejectedError::Corrupt => Self::Corrupt,
            SnapshotRejectedError::UnsupportedFormat => Self::UnsupportedFormat,
            SnapshotRejectedError::FormatMismatch => Self::FormatMismatch,
        }
    }
}

impl From<FsError> for SnapshotFailureError {
    fn from(error: FsError) -> Self {
        ImageUnreadableError::from(error).into()
    }
}

impl From<ImageUnreadableError> for SnapshotFailureError {
    fn from(error: ImageUnreadableError) -> Self {
        match error {
            ImageUnreadableError::NotFound => Self::NotFound,
            ImageUnreadableError::NotRegularFile => Self::NotRegularFile,
            ImageUnreadableError::TooLarge => Self::TooLarge,
            ImageUnreadableError::UnsupportedFormat => Self::UnsupportedFormat,
            ImageUnreadableError::InvalidPath
            | ImageUnreadableError::HomeNotSet
            | ImageUnreadableError::OutsideWorkspace => Self::InvalidPath,
            ImageUnreadableError::AccessDenied => Self::Host(HostFailureError::PermissionDenied),
            ImageUnreadableError::Unreadable(detail) => Self::Host(HostFailureError::Other(detail)),
        }
    }
}

/// What a stream of bytes turned out to be on the way past.
struct SnapshotMetadata {
    digest_hex: String,
    media_type: &'static str,
}

/// A directory the runtime keeps image snapshots in.
///
/// The path travels with the handle because an attachment records where its
/// snapshot is as text, and that text has to be a path the next process can
/// open.
pub struct SnapshotDirectory {
    dir: Arc<dyn PrivateDirHandle>,
    path: PathBuf,
    tracer: Arc<Tracer>,
}

impl std::fmt::Debug for SnapshotDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotDirectory")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl SnapshotDirectory {
    /// The directory `dir` holds, which callers know by `path`.
    #[must_use]
    pub fn new(dir: Arc<dyn PrivateDirHandle>, path: impl Into<PathBuf>) -> Self {
        Self {
            dir,
            path: path.into(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    /// The same directory, with cleanup failures written to `tracer`.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Arc<Tracer>) -> Self {
        self.tracer = tracer;
        self
    }

    /// Opens the `name` directory under `parent`, creating it private if it is
    /// not there.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError::PathUnsafe`] for a name that is not a single
    /// component, and whatever the host reports otherwise.
    pub async fn open_or_create(
        parent: &Arc<dyn PrivateDirHandle>,
        parent_path: impl AsRef<Path>,
        name: &str,
    ) -> Result<Self, SnapshotFailureError> {
        let leaf = LeafName::new(name).map_err(|_| SnapshotFailureError::PathUnsafe)?;
        let opened = parent.open_or_create_child_dir(&leaf, Mode::PRIVATE_DIR).await?;
        let created = opened.was_created();
        let directory = Self::new(opened.into_handle(), parent_path.as_ref().join(leaf.as_str()));
        if created {
            parent.sync().await?;
        }
        Ok(directory)
    }

    /// Where this directory is, as an attachment records it.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The handle underneath, for a caller that has to reach it directly.
    #[must_use]
    pub fn handle(&self) -> &Arc<dyn PrivateDirHandle> {
        &self.dir
    }

    /// Snapshots the image at `attachment.path`, recording where it landed.
    ///
    /// A snapshot the attachment already carried is replaced and the old one is
    /// let go of, unless the new snapshot landed under the same name, which is
    /// what happens when nothing about the bytes changed.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError`] naming the one thing that stopped it.
    pub async fn capture(
        &self,
        reader: &ImageReader,
        attachment: &mut ImageAttachment,
        budget: &CaptureBudget,
    ) -> Result<(), SnapshotFailureError> {
        if attachment.id == 0 {
            return Err(SnapshotFailureError::InvalidImageId);
        }
        budget.check()?;
        let source = PathBuf::from(&attachment.path);
        self.store(reader, &source, attachment, budget).await
    }

    /// Snapshots every image, rolling the finished ones back if one fails.
    ///
    /// # Errors
    ///
    /// Returns whatever stopped the image that failed, after the snapshots
    /// taken before it have been let go of.
    pub async fn capture_all(
        &self,
        reader: &ImageReader,
        attachments: &mut [ImageAttachment],
        budget: &CaptureBudget,
    ) -> Result<(), SnapshotFailureError> {
        for index in 0..attachments.len() {
            let outcome = self.capture(reader, &mut attachments[index], budget).await;
            if let Err(failure) = outcome {
                self.discard_snapshots(&mut attachments[..index]).await;
                return Err(failure);
            }
        }
        Ok(())
    }

    /// Snapshots the file that was admitted as `expected_identity`, refusing
    /// anything that took its place since.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError::TargetChanged`] when the path no longer names
    /// the file that was admitted, and [`SnapshotFailureError`] otherwise.
    pub async fn capture_bound(
        &self,
        reader: &ImageReader,
        canonical_path: &Path,
        expected_identity: trogonai_harness_types::FileIdentity,
        image_id: usize,
        budget: &CaptureBudget,
    ) -> Result<ImageAttachment, SnapshotFailureError> {
        if !canonical_path.is_absolute() {
            return Err(SnapshotFailureError::InvalidPath);
        }
        if image_id == 0 {
            return Err(SnapshotFailureError::InvalidImageId);
        }
        budget.check()?;

        let admitted = reader
            .open_vision_regular_file(canonical_path)
            .await
            .map_err(|failure| match failure {
                ImageUnreadableError::NotRegularFile => SnapshotFailureError::TargetChanged,
                other => other.into(),
            })?;
        if admitted.identity != expected_identity {
            return Err(SnapshotFailureError::TargetChanged);
        }

        let mut attachment = ImageAttachment {
            id: image_id,
            path: canonical_path.to_string_lossy().into_owned(),
            media_type: String::new(),
            snapshot_path: None,
            snapshot_sha256: None,
        };
        self.store(reader, canonical_path, &mut attachment, budget).await?;
        Ok(attachment)
    }

    /// Snapshots bytes that are already in hand rather than a file on disk.
    ///
    /// The clipboard is the one source that arrives this way: the host hands
    /// over the image itself, so there is no file to copy and none to clean up
    /// afterwards. The snapshot that comes out is the same snapshot a file
    /// would have produced.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError`] naming the one thing that stopped it.
    pub async fn capture_bytes(
        &self,
        attachment: &mut ImageAttachment,
        bytes: &[u8],
        budget: &CaptureBudget,
    ) -> Result<(), SnapshotFailureError> {
        if attachment.id == 0 {
            return Err(SnapshotFailureError::InvalidImageId);
        }
        budget.check()?;
        self.store_bytes(attachment, bytes, budget).await
    }

    /// Reads the snapshot an image recorded and checks it against the record.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError`] naming what did not agree.
    pub async fn load_verified(
        &self,
        attachment: &ImageAttachment,
        budget: &CaptureBudget,
    ) -> Result<VerifiedSnapshot, SnapshotFailureError> {
        let path = attachment
            .snapshot_path
            .as_ref()
            .ok_or(SnapshotFailureError::MissingSnapshot)?;
        let expected = attachment
            .snapshot_sha256
            .as_ref()
            .ok_or(SnapshotFailureError::MissingSnapshot)?;
        if expected.len() != SNAPSHOT_DIGEST_HEX_LEN {
            return Err(SnapshotFailureError::InvalidDigest);
        }
        budget.check()?;

        let name = self.leaf_within(path)?;
        let file = self
            .dir
            .open_child_file(&name)
            .await?
            .ok_or(SnapshotFailureError::NotFound)?;
        let stat = file.stat().await?;
        if !stat.is_lone_file() {
            return Err(SnapshotFailureError::NotRegularFile);
        }
        if stat.size > MAX_IMAGE_BYTES as u64 {
            return Err(SnapshotFailureError::TooLarge);
        }
        let bytes = file.read_all(MAX_IMAGE_BYTES).await?;
        budget.check()?;
        Ok(VerifiedSnapshot::verify(attachment, bytes)?)
    }

    /// Writes a second, independent copy of a verified snapshot under `new_id`.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError`] when the source snapshot does not verify or
    /// the copy cannot be written.
    pub async fn copy_verified(
        &self,
        attachment: &ImageAttachment,
        new_id: usize,
    ) -> Result<ImageAttachment, SnapshotFailureError> {
        if new_id == 0 {
            return Err(SnapshotFailureError::InvalidImageId);
        }
        let source_digest = attachment
            .snapshot_sha256
            .clone()
            .ok_or(SnapshotFailureError::MissingSnapshot)?;
        let verified = self.load_verified(attachment, &CaptureBudget::unbounded()).await?;

        let base = self.temporary_base(new_id, "clone")?;
        let (temp_name, mut destination) = self.dir.create_temp_child(&base, Mode::PRIVATE_FILE).await?;
        let written = write_and_sync(destination.as_mut(), verified.bytes()).await;
        if let Err(failure) = written {
            self.remove_quietly(&temp_name, "clone_snapshot_temp").await;
            return Err(failure);
        }

        let final_name = self.final_name(new_id, &source_digest)?;
        if let Err(failure) = self.dir.rename_child(&temp_name, &final_name).await {
            self.remove_quietly(&temp_name, "clone_snapshot_temp").await;
            return Err(failure.into());
        }
        if let Err(failure) = self.dir.sync().await {
            self.remove_quietly(&final_name, "clone_snapshot_final").await;
            return Err(failure.into());
        }

        Ok(ImageAttachment {
            id: new_id,
            path: attachment.path.clone(),
            media_type: verified.media_type().to_owned(),
            snapshot_path: Some(self.child_path(&final_name)),
            snapshot_sha256: Some(source_digest),
        })
    }

    /// Lets go of the snapshot an image recorded, and of the record of it.
    pub async fn discard_snapshot(&self, attachment: &mut ImageAttachment) {
        if let Some(path) = attachment.snapshot_path.take() {
            self.delete_snapshot_path(&path, "discard_snapshot").await;
        }
        attachment.snapshot_sha256 = None;
    }

    /// Lets go of every snapshot the images recorded, deleting each file once.
    pub async fn discard_snapshots(&self, attachments: &mut [ImageAttachment]) {
        for path in collect_unreferenced(attachments, &[]) {
            self.delete_snapshot_path(&path, "discard_snapshot_slice").await;
        }
        for attachment in attachments {
            attachment.snapshot_path = None;
            attachment.snapshot_sha256 = None;
        }
    }

    /// Deletes the snapshot files that none of `retained` still points at.
    pub async fn delete_unreferenced(&self, candidates: &[ImageAttachment], retained: &[ImageAttachment]) {
        for path in collect_unreferenced(candidates, retained) {
            self.delete_snapshot_path(&path, "discard_unreferenced_snapshot").await;
        }
    }

    /// Streams the source in, then renames it to the name its digest earns.
    async fn store(
        &self,
        reader: &ImageReader,
        source: &Path,
        attachment: &mut ImageAttachment,
        budget: &CaptureBudget,
    ) -> Result<(), SnapshotFailureError> {
        let source_metadata = reader.files().metadata(source).await?;
        if !source_metadata.is_file {
            return Err(SnapshotFailureError::NotRegularFile);
        }
        if source_metadata.len > MAX_IMAGE_BYTES as u64 {
            return Err(SnapshotFailureError::TooLarge);
        }

        let base = self.temporary_base(attachment.id, "source")?;
        let (temp_name, mut destination) = self.dir.create_temp_child(&base, Mode::PRIVATE_FILE).await?;
        let staged = stream_source_to_file(reader, source, budget, destination.as_mut()).await;
        drop(destination);
        self.finish(attachment, &temp_name, staged, budget).await
    }

    /// Writes bytes that are already in hand as this image's snapshot.
    async fn store_bytes(
        &self,
        attachment: &mut ImageAttachment,
        bytes: &[u8],
        budget: &CaptureBudget,
    ) -> Result<(), SnapshotFailureError> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(SnapshotFailureError::TooLarge);
        }
        let base = self.temporary_base(attachment.id, "source")?;
        let (temp_name, mut destination) = self.dir.create_temp_child(&base, Mode::PRIVATE_FILE).await?;
        let staged = stage_bytes(destination.as_mut(), bytes, budget).await;
        drop(destination);
        self.finish(attachment, &temp_name, staged, budget).await
    }

    /// Renames a staged snapshot into place and records it on the attachment.
    ///
    /// Nothing half-done is left under a name: whatever fails, the staged file
    /// or the renamed one goes with it, and the attachment is only written to
    /// once the snapshot is on the disk under a name that will still be there.
    async fn finish(
        &self,
        attachment: &mut ImageAttachment,
        temp_name: &LeafName,
        staged: Result<SnapshotMetadata, SnapshotFailureError>,
        budget: &CaptureBudget,
    ) -> Result<(), SnapshotFailureError> {
        let metadata = match staged {
            Ok(metadata) => metadata,
            Err(failure) => {
                self.remove_quietly(temp_name, "capture_source_temp").await;
                return Err(failure);
            }
        };

        let promoted = self
            .promote(attachment.id, temp_name, &metadata.digest_hex, budget)
            .await;
        let final_name = match promoted {
            Ok(name) => name,
            Err(failure) => {
                self.remove_quietly(temp_name, "capture_source_temp").await;
                return Err(failure);
            }
        };

        let settled = match self.dir.sync().await {
            Ok(()) => budget.check().map_err(SnapshotFailureError::from),
            Err(failure) => Err(failure.into()),
        };
        if let Err(failure) = settled {
            self.remove_quietly(&final_name, "capture_final").await;
            return Err(failure);
        }

        let final_path = self.child_path(&final_name);
        let replaced = attachment.snapshot_path.replace(final_path.clone());
        attachment.media_type = metadata.media_type.to_owned();
        attachment.snapshot_sha256 = Some(metadata.digest_hex);
        if let Some(old) = replaced
            && old != final_path
        {
            self.delete_snapshot_path(&old, "replaced_snapshot").await;
        }
        Ok(())
    }

    /// Renames the staged file to the name its digest earns.
    async fn promote(
        &self,
        image_id: usize,
        temp_name: &LeafName,
        digest_hex: &str,
        budget: &CaptureBudget,
    ) -> Result<LeafName, SnapshotFailureError> {
        let final_name = self.final_name(image_id, digest_hex)?;
        budget.check()?;
        self.dir.rename_child(temp_name, &final_name).await?;
        Ok(final_name)
    }

    /// The name a snapshot of `image_id` with this digest is filed under.
    fn final_name(&self, image_id: usize, digest_hex: &str) -> Result<LeafName, SnapshotFailureError> {
        let short = digest_hex.get(..16).ok_or(SnapshotFailureError::InvalidDigest)?;
        LeafName::new(format!("image-{image_id}-{short}.bin")).map_err(|_| SnapshotFailureError::PathUnsafe)
    }

    /// The name a half-written snapshot of `image_id` is staged beside.
    fn temporary_base(&self, image_id: usize, kind: &str) -> Result<LeafName, SnapshotFailureError> {
        LeafName::new(format!("image-{image_id}.{kind}")).map_err(|_| SnapshotFailureError::PathUnsafe)
    }

    /// Where a child of this directory is, as an attachment records it.
    fn child_path(&self, name: &LeafName) -> String {
        self.path.join(name.as_str()).to_string_lossy().into_owned()
    }

    /// The name `path` has inside this directory, if it names one at all.
    fn leaf_within(&self, path: &str) -> Result<LeafName, SnapshotFailureError> {
        let path = Path::new(path);
        if path.parent() != Some(self.path.as_path()) {
            return Err(SnapshotFailureError::PathUnsafe);
        }
        let name = path.file_name().ok_or(SnapshotFailureError::PathUnsafe)?;
        let name = name.to_str().ok_or(SnapshotFailureError::PathUnsafe)?;
        LeafName::new(name).map_err(|_| SnapshotFailureError::PathUnsafe)
    }

    /// Deletes a recorded snapshot path, saying so in the trace if it cannot.
    async fn delete_snapshot_path(&self, path: &str, reason: &str) {
        match self.leaf_within(path) {
            Ok(name) => self.remove_quietly(&name, reason).await,
            Err(failure) => {
                let err = failure.label();
                trace_log!(
                    self.tracer,
                    "images",
                    "event=snapshot_cleanup_failed reason={reason} err={err}"
                );
            }
        }
    }

    /// Deletes a child, saying so in the trace if it cannot.
    ///
    /// A name that is already gone is the outcome that was asked for, so it is
    /// not reported.
    async fn remove_quietly(&self, name: &LeafName, reason: &str) {
        match self.dir.remove_child(name).await {
            Ok(()) | Err(HostFailureError::NotFound) => {}
            Err(failure) => {
                let err = failure.name();
                trace_log!(
                    self.tracer,
                    "images",
                    "event=snapshot_cleanup_failed reason={reason} err={err}"
                );
            }
        }
    }
}

/// Makes a snapshot directory nothing else is using, under `parent`.
///
/// # Errors
///
/// Returns [`SnapshotFailureError::DirectoryTaken`] when every name was taken, and
/// whatever the host reported otherwise.
pub async fn create_temp_snapshot_dir(
    parent: &Arc<dyn PrivateDirHandle>,
    parent_path: impl AsRef<Path>,
    entropy: &dyn Entropy,
) -> Result<SnapshotDirectory, SnapshotFailureError> {
    let parent_path = parent_path.as_ref();
    for _ in 0..TEMP_DIRECTORY_ATTEMPTS {
        let mut suffix = [0u8; 8];
        entropy.fill(&mut suffix);
        let name = LeafName::new(format!("trogonai-image-snapshots-{:016x}", u64::from_ne_bytes(suffix)))
            .map_err(|_| SnapshotFailureError::PathUnsafe)?;
        let opened = parent.open_or_create_child_dir(&name, Mode::PRIVATE_DIR).await?;
        if let Opened::Created(dir) = opened {
            parent.sync().await?;
            return Ok(SnapshotDirectory::new(dir, parent_path.join(name.as_str())));
        }
    }
    Err(SnapshotFailureError::DirectoryTaken)
}

/// Removes a snapshot directory and everything under it.
///
/// A directory that was never made is nothing to clean up, and a cleanup that
/// fails is said out loud rather than reported: the caller is on its way out
/// and has nothing left to do about it.
pub async fn cleanup_snapshot_dir(parent: &Arc<dyn PrivateDirHandle>, name: &str, tracer: &Tracer) {
    if name.is_empty() {
        return;
    }
    let Ok(leaf) = LeafName::new(name) else {
        trace_log!(
            tracer,
            "images",
            "event=snapshot_directory_cleanup_failed err=ImageSnapshotPathUnsafe"
        );
        return;
    };
    if let Err(failure) = parent.remove_child_tree(&leaf).await {
        let err = failure.name();
        trace_log!(tracer, "images", "event=snapshot_directory_cleanup_failed err={err}");
    }
}

/// The distinct snapshot paths in `candidates` that no image in `retained`
/// still points at.
fn collect_unreferenced(candidates: &[ImageAttachment], retained: &[ImageAttachment]) -> Vec<String> {
    let collector = CollectedPaths::default();
    discard_unreferenced_snapshots(&collector, candidates, retained);
    collector.into_paths()
}

/// A discarder that answers with the paths rather than deleting them.
#[derive(Default)]
struct CollectedPaths {
    paths: Mutex<Vec<String>>,
}

impl CollectedPaths {
    fn into_paths(self) -> Vec<String> {
        self.paths.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SnapshotDiscarder for CollectedPaths {
    fn discard(&self, path: &str) {
        self.paths
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(path.to_owned());
    }
}

/// Copies the source into the open destination, hashing and sniffing on the way.
async fn stream_source_to_file(
    reader: &ImageReader,
    source: &Path,
    budget: &CaptureBudget,
    destination: &mut dyn PrivateFileHandle,
) -> Result<SnapshotMetadata, SnapshotFailureError> {
    let mut hasher = Sha256::new();
    let mut header: Vec<u8> = Vec::with_capacity(HEADER_BYTES);
    let mut written: u64 = 0;
    loop {
        budget.check()?;
        let chunk = reader
            .files()
            .read_range(source, written, TRANSFER_BUFFER_BYTES)
            .await?;
        if chunk.is_empty() {
            break;
        }
        if chunk.len() as u64 > MAX_IMAGE_BYTES as u64 - written {
            return Err(SnapshotFailureError::TooLarge);
        }
        if header.len() < HEADER_BYTES {
            let wanted = HEADER_BYTES - header.len();
            header.extend_from_slice(&chunk[..wanted.min(chunk.len())]);
        }
        hasher.update(&chunk);
        destination.write_at(written, &chunk).await?;
        written += chunk.len() as u64;
    }
    budget.check()?;
    destination.sync().await?;

    let media_type = detect_media_type_from_bytes(&header).ok_or(SnapshotFailureError::UnsupportedFormat)?;
    Ok(SnapshotMetadata {
        digest_hex: trogonai_harness_types::hex::encode(&hasher.finalize()),
        media_type,
    })
}

/// Writes bytes already in hand, hashing and sniffing them on the way past.
async fn stage_bytes(
    destination: &mut dyn PrivateFileHandle,
    bytes: &[u8],
    budget: &CaptureBudget,
) -> Result<SnapshotMetadata, SnapshotFailureError> {
    budget.check()?;
    let media_type = detect_media_type_from_bytes(bytes).ok_or(SnapshotFailureError::UnsupportedFormat)?;
    write_and_sync(destination, bytes).await?;
    budget.check()?;
    Ok(SnapshotMetadata {
        digest_hex: trogonai_harness_types::hex::encode(&Sha256::digest(bytes)),
        media_type,
    })
}

/// Writes the whole of `bytes` and puts them on the disk.
async fn write_and_sync(destination: &mut dyn PrivateFileHandle, bytes: &[u8]) -> Result<(), SnapshotFailureError> {
    destination.write_all(bytes).await?;
    destination.sync().await?;
    Ok(())
}

#[cfg(test)]
mod tests;
