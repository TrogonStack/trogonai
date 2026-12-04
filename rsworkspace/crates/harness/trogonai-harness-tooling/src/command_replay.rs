//! Keeping a command's output so it can be shown again.
//!
//! Small captures stay in memory. One that outgrows its inline limit is spilled
//! to a file the session owns, and the file is renamed after its digest once it
//! is closed, so the name is enough to tell that the bytes behind it are still
//! the bytes that were written.
//!
//! Recording must never change what a command does. Every storage failure
//! degrades the capture to unavailable rather than being reported to the caller,
//! which is why nothing here returns an error for the append path.

use core::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use trogonai_harness_types::{ArtifactHandle, CommandOutputReplay, CommandOutputReplayDescriptor, ContentHash};

use crate::command_output::{CanonicalOutput, Stream};

mod constants;
pub use constants::{
    FRAME_HEADER_BYTES, MAX_FRAME_PAYLOAD_BYTES, MAX_PUBLIC_HANDLE_BYTES, MODEL_HANDLE_NOTICE_RESERVE_BYTES,
    REPLAY_MAGIC, SPOOL_SUFFIX,
};
use constants::{MODEL_HANDLE_PREFIX, MODEL_HANDLE_SUFFIX};

#[cfg(test)]
pub(crate) mod memory_store;
mod unsaved;
pub use unsaved::UnsavedReplay;

/// Whether a capture must survive for a later turn or may be dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CapturePolicy {
    /// Retention is best effort.
    #[default]
    BestEffort,
    /// The capture is required for correctness.
    Required,
}

/// Why a replay handle could not be appended to model output.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelHandleNoticeError {
    /// The handle exceeded [`MAX_PUBLIC_HANDLE_BYTES`].
    #[error("replay handle exceeds the public limit")]
    InvalidReplayHandle,
}

/// Appends the replay-handle notice the model reads when output was spilled.
///
/// # Errors
///
/// Returns [`ModelHandleNoticeError::InvalidReplayHandle`] when `handle` is
/// longer than [`MAX_PUBLIC_HANDLE_BYTES`].
pub fn append_model_handle_notice(model_output: &str, handle: &str) -> Result<String, ModelHandleNoticeError> {
    if handle.len() > MAX_PUBLIC_HANDLE_BYTES {
        return Err(ModelHandleNoticeError::InvalidReplayHandle);
    }
    Ok(format!(
        "{model_output}{MODEL_HANDLE_PREFIX}{handle}{MODEL_HANDLE_SUFFIX}"
    ))
}

/// Why a capture could not be recorded or read back.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    /// A frame names a stream that does not exist.
    #[error("a replay frame names a stream that does not exist")]
    InvalidStream,
    /// A frame claims more bytes than a frame may carry.
    #[error("a replay frame is larger than a replay frame may be")]
    FrameTooLarge,
    /// A frame claims no bytes, which nothing ever writes.
    #[error("a replay frame carries no bytes")]
    EmptyFrame,
    /// The bytes do not begin the way framed replay bytes begin.
    #[error("the framed bytes do not begin with the replay header")]
    InvalidHeader,
    /// The bytes end inside a frame.
    #[error("the framed bytes end inside a frame")]
    TruncatedFrame,
    /// Replaying this would cost more than the caller allowed.
    #[error("the framed output is larger than the comparison limit allows")]
    ComparisonTooLarge,
    /// There is nowhere to spill to, so a capture cannot outgrow memory.
    #[error("there is nowhere to spool output to")]
    StoreUnavailable,
    /// What is stored is not the size the descriptor claims.
    #[error("the spool is not the size its descriptor claims")]
    SizeMismatch,
    /// The store ran out of bytes inside a frame it had already promised.
    #[error("the spool ended before the bytes a frame claims")]
    UnexpectedEnd,
    /// The store itself failed.
    #[error("the artifact store failed: {0}")]
    Spool(#[from] SpoolError),
    /// Required capture could not complete.
    #[error("command output could not be captured")]
    CaptureFailed,
}

/// Why an artifact store refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpoolError {
    /// Something is already stored under that name.
    #[error("the name is already taken")]
    AlreadyExists,
    /// Nothing is stored under that name.
    #[error("nothing is stored under that name")]
    NotFound,
    /// The store refused for a reason of its own.
    #[error("the store refused: {0}")]
    Refused(String),
}

/// Where a capture too large for memory is spilled to.
///
/// The store mints spool names itself.
#[async_trait]
pub trait ReplaySpoolStore: Send + Sync {
    /// Creates a file nothing else can be holding, and names it.
    async fn create_spool(&self) -> Result<(ArtifactHandle, Box<dyn ReplaySpoolFile>), SpoolError>;

    /// Opens a spool for reading.
    async fn open_spool(&self, handle: &ArtifactHandle) -> Result<Box<dyn ReplaySpoolFile>, SpoolError>;

    /// Renames a spool, which is how a sealed one takes its digest.
    async fn rename(&self, from: &ArtifactHandle, to: &ArtifactHandle) -> Result<(), SpoolError>;

    /// Removes a spool.
    async fn delete(&self, handle: &ArtifactHandle) -> Result<(), SpoolError>;

    /// Whether a name that a failed rename may or may not have created is there.
    ///
    /// A rename that reports failure can still have happened. The capture asks
    /// this so it deletes the name the bytes actually ended up under rather than
    /// orphaning them.
    async fn has_indeterminate_entry(&self, handle: &ArtifactHandle) -> bool;
}

/// One open spool file.
#[async_trait]
pub trait ReplaySpoolFile: Send + Sync {
    /// Appends bytes.
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), SpoolError>;

    /// Flushes what has been written to storage.
    async fn sync(&mut self) -> Result<(), SpoolError>;

    /// How many bytes are stored.
    async fn size_bytes(&mut self) -> Result<usize, SpoolError>;

    /// Reads exactly this range, or fewer bytes if the file ends first.
    async fn read_range(&mut self, offset: usize, len: usize) -> Result<Vec<u8>, SpoolError>;
}

/// One recorded callback: the bytes one stream produced in one go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayFrame {
    /// Which stream wrote them.
    pub stream: Stream,
    /// What was written.
    pub payload: Vec<u8>,
}

/// The header of one frame, decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameHeader {
    stream: Stream,
    payload_len: usize,
}

fn encode_frame_header(stream: Stream, payload_len: usize) -> [u8; FRAME_HEADER_BYTES] {
    let mut header = [0_u8; FRAME_HEADER_BYTES];
    header[0] = match stream {
        Stream::Stdout => 0,
        Stream::Stderr => 1,
    };
    header[1..].copy_from_slice(&(payload_len as u64).to_le_bytes());
    header
}

fn decode_frame_header(header: &[u8; FRAME_HEADER_BYTES]) -> Result<FrameHeader, ReplayError> {
    let stream = match header[0] {
        0 => Stream::Stdout,
        1 => Stream::Stderr,
        _ => return Err(ReplayError::InvalidStream),
    };
    let mut length_bytes = [0_u8; 8];
    length_bytes.copy_from_slice(&header[1..]);
    let payload_len = usize::try_from(u64::from_le_bytes(length_bytes)).map_err(|_| ReplayError::FrameTooLarge)?;
    if payload_len == 0 {
        return Err(ReplayError::EmptyFrame);
    }
    if payload_len > MAX_FRAME_PAYLOAD_BYTES {
        return Err(ReplayError::FrameTooLarge);
    }
    Ok(FrameHeader { stream, payload_len })
}

/// Rebuilds what a command's output looked like from framed bytes held in memory.
///
/// Stops with [`ReplayError::ComparisonTooLarge`] rather than returning a prefix,
/// because a prefix compares equal to things it is not.
pub fn canonicalize_framed_bytes(bytes: &[u8], max_payload_bytes: usize) -> Result<CanonicalOutput, ReplayError> {
    let mut output = CanonicalOutput::default();
    let mut payload_bytes: usize = 0;
    for frame in frames(bytes)? {
        let frame = frame?;
        payload_bytes = payload_bytes
            .checked_add(frame.payload.len())
            .ok_or(ReplayError::ComparisonTooLarge)?;
        if payload_bytes > max_payload_bytes {
            return Err(ReplayError::ComparisonTooLarge);
        }
        output.append(frame.stream, frame.payload);
    }
    output.finish();
    Ok(output)
}

/// Walks the frames of framed bytes held in memory.
///
/// Checks the header once, here, so an iterator that exists is one whose bytes
/// began the way framed bytes begin.
pub fn frames(bytes: &[u8]) -> Result<Frames<'_>, ReplayError> {
    if bytes.len() < REPLAY_MAGIC.len() || &bytes[..REPLAY_MAGIC.len()] != REPLAY_MAGIC {
        return Err(ReplayError::InvalidHeader);
    }
    Ok(Frames {
        bytes,
        offset: REPLAY_MAGIC.len(),
    })
}

/// The frames of framed bytes held in memory.
#[derive(Debug)]
pub struct Frames<'b> {
    bytes: &'b [u8],
    offset: usize,
}

impl<'b> Iterator for Frames<'b> {
    type Item = Result<BorrowedFrame<'b>, ReplayError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset == self.bytes.len() {
            return None;
        }
        if self.bytes.len() - self.offset < FRAME_HEADER_BYTES {
            self.offset = self.bytes.len();
            return Some(Err(ReplayError::TruncatedFrame));
        }
        let mut header = [0_u8; FRAME_HEADER_BYTES];
        header.copy_from_slice(&self.bytes[self.offset..self.offset + FRAME_HEADER_BYTES]);
        let decoded = match decode_frame_header(&header) {
            Ok(decoded) => decoded,
            Err(error) => {
                self.offset = self.bytes.len();
                return Some(Err(error));
            }
        };
        let payload_start = self.offset + FRAME_HEADER_BYTES;
        let Some(next_offset) = payload_start.checked_add(decoded.payload_len) else {
            self.offset = self.bytes.len();
            return Some(Err(ReplayError::TruncatedFrame));
        };
        if next_offset > self.bytes.len() {
            self.offset = self.bytes.len();
            return Some(Err(ReplayError::TruncatedFrame));
        }
        self.offset = next_offset;
        Some(Ok(BorrowedFrame {
            stream: decoded.stream,
            payload: &self.bytes[payload_start..next_offset],
        }))
    }
}

/// One recorded callback, borrowed from the bytes it was framed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorrowedFrame<'b> {
    /// Which stream wrote them.
    pub stream: Stream,
    /// What was written.
    pub payload: &'b [u8],
}

/// Reads a spooled capture back one frame at a time.
///
/// Here a caller that wants bytes iterates the payload it is handed, so there are not two
/// positions in one file that can disagree.
pub struct SpoolReader {
    file: Box<dyn ReplaySpoolFile>,
    size: usize,
    offset: usize,
}

impl fmt::Debug for SpoolReader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SpoolReader")
            .field("size", &self.size)
            .field("offset", &self.offset)
            .finish_non_exhaustive()
    }
}

impl SpoolReader {
    /// Opens a spool, if what is stored is what the descriptor describes.
    pub async fn open(
        store: &dyn ReplaySpoolStore,
        descriptor: &CommandOutputReplayDescriptor,
    ) -> Result<Self, ReplayError> {
        let handle =
            ArtifactHandle::new(descriptor.handle.clone(), SPOOL_SUFFIX).map_err(|_| ReplayError::InvalidHeader)?;
        let mut file = store.open_spool(&handle).await?;
        let size = file.size_bytes().await?;
        if size != descriptor.framed_bytes {
            return Err(ReplayError::SizeMismatch);
        }
        if size < REPLAY_MAGIC.len() {
            return Err(ReplayError::InvalidHeader);
        }
        let magic = read_exact(file.as_mut(), 0, REPLAY_MAGIC.len()).await?;
        if magic != REPLAY_MAGIC {
            return Err(ReplayError::InvalidHeader);
        }
        Ok(Self {
            file,
            size,
            offset: REPLAY_MAGIC.len(),
        })
    }

    /// The next frame, or `None` once the spool is exhausted.
    pub async fn next(&mut self) -> Result<Option<ReplayFrame>, ReplayError> {
        if self.offset == self.size {
            return Ok(None);
        }
        if self.size - self.offset < FRAME_HEADER_BYTES {
            return Err(ReplayError::TruncatedFrame);
        }
        let header_bytes = read_exact(self.file.as_mut(), self.offset, FRAME_HEADER_BYTES).await?;
        let mut header = [0_u8; FRAME_HEADER_BYTES];
        header.copy_from_slice(&header_bytes);
        let decoded = decode_frame_header(&header)?;
        let payload_start = self.offset + FRAME_HEADER_BYTES;
        let next_offset = payload_start
            .checked_add(decoded.payload_len)
            .ok_or(ReplayError::TruncatedFrame)?;
        if next_offset > self.size {
            return Err(ReplayError::TruncatedFrame);
        }
        let payload = read_exact(self.file.as_mut(), payload_start, decoded.payload_len).await?;
        self.offset = next_offset;
        Ok(Some(ReplayFrame {
            stream: decoded.stream,
            payload,
        }))
    }
}

async fn read_exact(file: &mut dyn ReplaySpoolFile, offset: usize, len: usize) -> Result<Vec<u8>, ReplayError> {
    let bytes = file.read_range(offset, len).await?;
    if bytes.len() != len {
        return Err(ReplayError::UnexpectedEnd);
    }
    Ok(bytes)
}

/// A spool that is on disk, and how much of it is framed bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpoolDescriptor {
    handle: ArtifactHandle,
    framed_bytes: usize,
}

impl SpoolDescriptor {
    fn view(&self) -> CommandOutputReplayDescriptor {
        CommandOutputReplayDescriptor {
            handle: self.handle.as_str().to_owned(),
            framed_bytes: self.framed_bytes,
        }
    }
}

struct OpenSpool {
    file: Box<dyn ReplaySpoolFile>,
    handle: ArtifactHandle,
    framed_bytes: usize,
}

enum CaptureState {
    /// Small enough to still be in memory.
    Buffered(Vec<u8>),
    /// Spilled to a file that is still open.
    Streaming(OpenSpool),
    /// Spilled, closed, and named after its digest.
    SealedFile(SpoolDescriptor),
    /// Something failed, and there is nothing to replay.
    Unavailable,
    /// Handed to result memory, which has not confirmed it yet.
    Retained(Option<SpoolDescriptor>),
    /// Finished with, one way or another.
    Consumed,
}

/// Everything one command wrote, kept so it can be shown again.
///
/// A capture moves through its states once. Recording never fails outward: a
/// storage failure degrades the capture and the command carries on, because a
/// command that behaves differently depending on whether its output could be
/// filed is not the command that was asked for.
pub struct Capture {
    inline_limit: usize,
    comparison_limit: usize,
    store: Option<Arc<dyn ReplaySpoolStore>>,
    capture_policy: CapturePolicy,
    state: CaptureState,
    had_output: bool,
    sealed: bool,
    content_hasher: Sha256,
    digest_started: bool,
    degradation: Option<ReplayError>,
}

impl fmt::Debug for Capture {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Capture")
            .field("inline_limit", &self.inline_limit)
            .field("comparison_limit", &self.comparison_limit)
            .field("had_output", &self.had_output)
            .field("sealed", &self.sealed)
            .field("degradation", &self.degradation)
            .finish_non_exhaustive()
    }
}

impl Capture {
    /// A capture that holds this many bytes before it spills.
    ///
    /// Without a store it never spills: it records what fits and degrades to
    /// unavailable at the byte that would not.
    #[must_use]
    pub fn new(inline_limit: usize, store: Option<Arc<dyn ReplaySpoolStore>>) -> Self {
        Self {
            inline_limit,
            comparison_limit: inline_limit,
            store,
            capture_policy: CapturePolicy::default(),
            state: CaptureState::Buffered(Vec::new()),
            had_output: false,
            sealed: false,
            content_hasher: Sha256::new(),
            digest_started: false,
            degradation: None,
        }
    }

    /// Sets whether retention is required before any output is recorded.
    pub fn set_policy_before_capture(&mut self, policy: CapturePolicy) {
        debug_assert!(!self.had_output && !self.sealed);
        self.capture_policy = policy;
    }

    /// Whether this capture must survive for a later turn.
    #[must_use]
    pub const fn policy(&self) -> CapturePolicy {
        self.capture_policy
    }

    /// Whether the command wrote anything at all.
    #[must_use]
    pub const fn has_output(&self) -> bool {
        self.had_output
    }

    /// How many payload bytes may be read back for a comparison.
    #[must_use]
    pub const fn comparison_limit(&self) -> usize {
        self.comparison_limit
    }

    /// Raises the comparison limit, which never goes below the inline limit.
    ///
    /// An inline capture is bounded by `inline_limit` whatever this says. A route
    /// whose executor can return more bytes in an ordinary result may compare a
    /// larger private spool.
    pub const fn set_comparison_limit(&mut self, limit: usize) {
        self.comparison_limit = if limit > self.inline_limit {
            limit
        } else {
            self.inline_limit
        };
    }

    /// Why this capture stopped recording, when it did.
    ///
    /// Keeping it lets a caller that has somewhere to log say what happened, without the
    /// capture having to be handed a tracer to record bytes.
    #[must_use]
    pub const fn degradation(&self) -> Option<&ReplayError> {
        self.degradation.as_ref()
    }

    /// Records bytes that a downstream callback has already accepted.
    ///
    /// Only accepted bytes are recorded, so a replay shows what the tool saw
    /// rather than what the process wrote.
    pub async fn append_accepted(&mut self, stream: Stream, bytes: &[u8]) {
        if bytes.is_empty() || self.sealed {
            return;
        }
        self.had_output = true;
        if let Err(error) = self.append_accepted_fallible(stream, bytes).await {
            self.make_unavailable(error).await;
            return;
        }
        self.update_digest(stream, bytes);
    }

    /// Records required command output.
    ///
    /// Any storage failure becomes visible so the execution owner can stop the command instead
    /// of losing later bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ReplayError::CaptureFailed`] when the capture is already
    /// unavailable or storage refuses the write.
    pub async fn append_accepted_required(&mut self, stream: Stream, bytes: &[u8]) -> Result<(), ReplayError> {
        if bytes.is_empty() || self.sealed {
            return Ok(());
        }
        if matches!(self.state, CaptureState::Unavailable) {
            return Err(ReplayError::CaptureFailed);
        }
        self.had_output = true;
        if let Err(error) = self.append_accepted_fallible(stream, bytes).await {
            self.make_unavailable(error).await;
            return Err(ReplayError::CaptureFailed);
        }
        self.update_digest(stream, bytes);
        Ok(())
    }

    fn update_digest(&mut self, stream: Stream, bytes: &[u8]) {
        if !self.digest_started {
            self.content_hasher.update(REPLAY_MAGIC);
            self.digest_started = true;
        }
        self.content_hasher.update(encode_frame_header(stream, bytes.len()));
        self.content_hasher.update(bytes);
    }

    async fn append_accepted_fallible(&mut self, stream: Stream, bytes: &[u8]) -> Result<(), ReplayError> {
        if u64::try_from(bytes.len()).is_err() {
            return Err(ReplayError::FrameTooLarge);
        }
        let header = encode_frame_header(stream, bytes.len());

        match &mut self.state {
            CaptureState::Buffered(buffered) => {
                let base_len = if buffered.is_empty() {
                    REPLAY_MAGIC.len()
                } else {
                    buffered.len()
                };
                let required = base_len
                    .checked_add(header.len())
                    .and_then(|with_header| with_header.checked_add(bytes.len()))
                    .ok_or(ReplayError::FrameTooLarge)?;
                if required <= self.inline_limit {
                    buffered.reserve_exact(required - buffered.len());
                    if buffered.is_empty() {
                        buffered.extend_from_slice(REPLAY_MAGIC);
                    }
                    buffered.extend_from_slice(&header);
                    buffered.extend_from_slice(bytes);
                    return Ok(());
                }
                self.promote_and_append(&header, bytes).await
            }
            CaptureState::Streaming(spool) => {
                spool.file.write_all(&header).await?;
                spool.file.write_all(bytes).await?;
                spool.framed_bytes = spool
                    .framed_bytes
                    .checked_add(header.len())
                    .and_then(|written| written.checked_add(bytes.len()))
                    .ok_or(ReplayError::FrameTooLarge)?;
                Ok(())
            }
            CaptureState::Unavailable
            | CaptureState::Retained(_)
            | CaptureState::Consumed
            | CaptureState::SealedFile(_) => Ok(()),
        }
    }

    async fn promote_and_append(&mut self, header: &[u8], bytes: &[u8]) -> Result<(), ReplayError> {
        let CaptureState::Buffered(buffered) = std::mem::replace(&mut self.state, CaptureState::Unavailable) else {
            return Ok(());
        };
        let Some(store) = self.store.clone() else {
            self.state = CaptureState::Buffered(buffered);
            return Err(ReplayError::StoreUnavailable);
        };
        let (handle, mut file) = match store.create_spool().await {
            Ok(spool) => spool,
            Err(error) => {
                self.state = CaptureState::Buffered(buffered);
                return Err(error.into());
            }
        };

        let opening: &[u8] = if buffered.is_empty() { REPLAY_MAGIC } else { &buffered };
        let framed_bytes = opening
            .len()
            .checked_add(header.len())
            .and_then(|written| written.checked_add(bytes.len()))
            .ok_or(ReplayError::FrameTooLarge)?;
        let written = async {
            file.write_all(opening).await?;
            file.write_all(header).await?;
            file.write_all(bytes).await?;
            Ok::<(), SpoolError>(())
        }
        .await;
        if let Err(error) = written {
            drop(file);
            let _ = store.delete(&handle).await;
            self.state = CaptureState::Buffered(buffered);
            return Err(error.into());
        }

        self.state = CaptureState::Streaming(OpenSpool {
            file,
            handle,
            framed_bytes,
        });
        Ok(())
    }

    /// Closes and flushes any spool before the capture leaves tool runtime.
    ///
    /// Idempotent, and the point after which nothing more is recorded.
    pub async fn seal(&mut self) {
        if let Err(error) = self.seal_fallible().await {
            self.make_unavailable(error).await;
        }
    }

    async fn seal_fallible(&mut self) -> Result<(), ReplayError> {
        if self.sealed {
            return Ok(());
        }
        self.sealed = true;
        let CaptureState::Streaming(_) = self.state else {
            return Ok(());
        };
        let CaptureState::Streaming(mut spool) = std::mem::replace(&mut self.state, CaptureState::Unavailable) else {
            return Ok(());
        };
        spool.file.sync().await?;
        let digest = ContentHash::from_bytes(self.content_hasher.clone().finalize().into());
        self.content_address_spool(&mut spool, &digest).await?;
        self.state = CaptureState::SealedFile(SpoolDescriptor {
            handle: spool.handle,
            framed_bytes: spool.framed_bytes,
        });
        Ok(())
    }

    async fn content_address_spool(&self, spool: &mut OpenSpool, digest: &ContentHash) -> Result<(), ReplayError> {
        let store = self.store.as_ref().ok_or(ReplayError::StoreUnavailable)?;
        let target = spool.handle.content_addressed(digest);
        match store.rename(&spool.handle, &target).await {
            Ok(()) => {
                spool.handle = target;
                Ok(())
            }
            Err(error) => {
                if store.has_indeterminate_entry(&target).await {
                    spool.handle = target;
                }
                Err(error.into())
            }
        }
    }

    /// Rebuilds what the command's output looked like, for comparing two runs.
    ///
    /// `None` means there is nothing to compare against: the capture degraded, or
    /// it has already been handed on.
    pub async fn canonicalize_for_comparison(&mut self) -> Result<Option<CanonicalOutput>, ReplayError> {
        self.seal().await;
        if !self.had_output {
            let mut empty = CanonicalOutput::default();
            empty.finish();
            return Ok(Some(empty));
        }
        let comparison_limit = self.comparison_limit;
        match &self.state {
            CaptureState::Buffered(buffered) => canonicalize_framed_bytes(buffered, comparison_limit).map(Some),
            CaptureState::SealedFile(descriptor) => {
                let store = self.store.as_ref().ok_or(ReplayError::StoreUnavailable)?;
                let mut reader = SpoolReader::open(store.as_ref(), &descriptor.view()).await?;
                let mut output = CanonicalOutput::default();
                let mut payload_bytes: usize = 0;
                while let Some(frame) = reader.next().await? {
                    payload_bytes = payload_bytes
                        .checked_add(frame.payload.len())
                        .ok_or(ReplayError::ComparisonTooLarge)?;
                    if payload_bytes > comparison_limit {
                        return Err(ReplayError::ComparisonTooLarge);
                    }
                    output.append(frame.stream, &frame.payload);
                }
                output.finish();
                Ok(Some(output))
            }
            CaptureState::Streaming(_)
            | CaptureState::Unavailable
            | CaptureState::Retained(_)
            | CaptureState::Consumed => Ok(None),
        }
    }

    /// Stages a durable descriptor for result memory to publish.
    ///
    /// The capture stays the cleanup owner until the caller says the memory was
    /// published, which is what [`Capture::release_retained`] and
    /// [`Capture::discard`] are the two answers to.
    pub async fn retain(&mut self) -> Option<CommandOutputReplay> {
        self.seal().await;
        if !self.had_output {
            self.abort().await;
            return None;
        }
        match std::mem::replace(&mut self.state, CaptureState::Consumed) {
            CaptureState::Buffered(buffered) => match self.materialize_inline(&buffered).await {
                Ok(descriptor) => {
                    let view = descriptor.view();
                    self.state = CaptureState::Retained(Some(descriptor));
                    Some(CommandOutputReplay::Available(view))
                }
                Err(error) => {
                    self.state = CaptureState::Buffered(buffered);
                    self.make_unavailable(error).await;
                    self.state = CaptureState::Retained(None);
                    Some(CommandOutputReplay::Unavailable)
                }
            },
            CaptureState::SealedFile(descriptor) => {
                let view = descriptor.view();
                self.state = CaptureState::Retained(Some(descriptor));
                Some(CommandOutputReplay::Available(view))
            }
            CaptureState::Unavailable => {
                self.state = CaptureState::Retained(None);
                Some(CommandOutputReplay::Unavailable)
            }
            CaptureState::Retained(descriptor) => {
                let answer = descriptor.as_ref().map_or(CommandOutputReplay::Unavailable, |value| {
                    CommandOutputReplay::Available(value.view())
                });
                self.state = CaptureState::Retained(descriptor);
                Some(answer)
            }
            CaptureState::Streaming(spool) => {
                self.state = CaptureState::Streaming(spool);
                None
            }
            CaptureState::Consumed => None,
        }
    }

    async fn materialize_inline(&self, buffered: &[u8]) -> Result<SpoolDescriptor, ReplayError> {
        let store = self.store.clone().ok_or(ReplayError::StoreUnavailable)?;
        let (handle, mut file) = store.create_spool().await?;
        let framed_bytes = buffered.len();

        let write = async {
            file.write_all(buffered).await?;
            file.sync().await?;
            Ok::<(), SpoolError>(())
        }
        .await;
        if let Err(error) = write {
            drop(file);
            let _ = store.delete(&handle).await;
            return Err(error.into());
        }

        let mut spool = OpenSpool {
            file,
            handle,
            framed_bytes,
        };
        let digest = ContentHash::of(buffered);
        if let Err(error) = self.content_address_spool(&mut spool, &digest).await {
            let orphan = spool.handle.clone();
            drop(spool);
            let _ = store.delete(&orphan).await;
            return Err(error);
        }
        Ok(SpoolDescriptor {
            handle: spool.handle,
            framed_bytes,
        })
    }

    /// Deletes a capture before result memory has staged it.
    ///
    /// Safe to call repeatedly, and safe to call on a capture that never
    /// recorded anything.
    pub async fn abort(&mut self) {
        match std::mem::replace(&mut self.state, CaptureState::Consumed) {
            CaptureState::Buffered(_) | CaptureState::Unavailable | CaptureState::Retained(_) => {}
            CaptureState::Streaming(spool) => self.delete_spool(spool.handle).await,
            CaptureState::SealedFile(descriptor) => self.delete_spool(descriptor.handle).await,
            CaptureState::Consumed => self.state = CaptureState::Consumed,
        }
    }

    /// Deletes a capture even after [`Capture::retain`] staged its descriptor.
    ///
    /// This is how a failed result-memory publication is rolled back.
    pub async fn discard(&mut self) {
        if let CaptureState::Retained(descriptor) = std::mem::replace(&mut self.state, CaptureState::Consumed) {
            if let Some(value) = descriptor {
                self.delete_spool(value.handle).await;
            }
            self.state = CaptureState::Consumed;
            return;
        }
        self.abort().await;
    }

    /// Lets go of a staged descriptor without deleting what it names.
    ///
    /// Called once the session owns the sidecar, whether because the publication
    /// succeeded or because something else rolled it back.
    pub async fn release_retained(&mut self) {
        match &self.state {
            CaptureState::Retained(_) | CaptureState::Consumed => {
                self.state = CaptureState::Consumed;
            }
            _ => self.abort().await,
        }
    }

    async fn make_unavailable(&mut self, error: ReplayError) {
        match std::mem::replace(&mut self.state, CaptureState::Unavailable) {
            CaptureState::Buffered(_) | CaptureState::Unavailable | CaptureState::Consumed => {}
            CaptureState::Streaming(spool) => self.delete_spool(spool.handle).await,
            CaptureState::SealedFile(descriptor) => self.delete_spool(descriptor.handle).await,
            CaptureState::Retained(_) => {}
        }
        self.degradation = Some(error);
    }

    async fn delete_spool(&self, handle: ArtifactHandle) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let _ = store.delete(&handle).await;
    }
}

#[cfg(test)]
mod tests;
