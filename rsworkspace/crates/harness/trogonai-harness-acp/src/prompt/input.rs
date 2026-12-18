//! What an editor's `session/prompt` frame actually said.
//!
//! A prompt arrives as a list of content blocks rather than a string, and two
//! of the three kinds mean something beyond their text. A `resource` block
//! naming a local file is a target the turn is about, so it is resolved and
//! handed to the context gatherer; one naming anything else is recorded as an
//! omission, because a person who attached a file and never saw it used is
//! owed the reason. An `image` block is decoded, given the next catalog id,
//! written into the message as a placeholder, and held until the turn
//! snapshots the bytes.

use std::path::Path;

use trogonai_harness_agent::context_contract::{
    ContextOmissionInput, ContextOmissionSummary, ContextOmissionSummaryBuilder, OmissionReason, ProviderLimits,
};
use trogonai_harness_agent::tool_preparation::ApplicableTarget;
use trogonai_harness_contracts::TargetEntryKind;
use trogonai_harness_contracts::provider::VerifiedAttachments;
use trogonai_harness_gateway::load_turn_images;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_images::store::{SnapshotDirectory, SnapshotFailureError};
use trogonai_harness_images::{
    CaptureAbandonedError, CaptureBudget, MAX_IMAGE_BYTES, capture_rejection_notice, image_placeholder,
};
use trogonai_harness_text::base64;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{ImageAttachment, ProviderImageLimits};

use crate::prompt::image_admission::{AdmissionOutcome, admit_off_thread};
use crate::prompt::prompt_failure::PromptInputFailure;
use crate::wire::ProtocolVersion;

/// One image block waiting to be snapshotted for the turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPromptImage {
    /// Catalog id this block will carry once captured.
    pub id: usize,
    /// Decoded bytes from the block's base64 payload.
    pub bytes: Vec<u8>,
    /// IANA media type from the block.
    pub media_type: String,
}

mod constants;
use constants::FILE_SCHEME;

/// A `file:` URI that named a plain local path, before it was resolved.
///
/// What it proves is what the checks are for - the URI names a file on this machine, spells an
/// absolute path, carries no `..`, and decodes without a NUL - so the only thing left for
/// [`local_file_target_path`] to do is ask the host where that path really leads.
///
/// The path is text rather than bytes because every path in this workspace is,
/// so a URI that decodes to something that is not UTF-8 is refused here rather
/// than resolved into a target no caller could hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFileUriPath(String);

impl LocalFileUriPath {
    /// Reads `uri_text` as a plain local file URI.
    ///
    /// `None` for everything else, which is one answer on purpose: a caller
    /// records the same omission whether the URI was remote, relative,
    /// escaping, or not a URI at all, because none of them name a file this
    /// turn may read.
    ///
    /// Percent escapes are required to be two hex digits.
    #[must_use]
    pub fn parse(uri_text: &str) -> Option<Self> {
        let (scheme, rest) = uri_text.split_once(':')?;
        if !scheme.eq_ignore_ascii_case(FILE_SCHEME) {
            return None;
        }
        // An authority is a host, a user, or a port, and this accepts none of
        // them, so the only `//` form left is the empty authority of
        // `file:///path`.
        let rest = if let Some(after) = rest.strip_prefix("//") {
            if !after.starts_with('/') {
                return None;
            }
            after
        } else {
            rest
        };
        if rest.contains('?') || rest.contains('#') {
            return None;
        }

        let decoded = percent_decode(rest)?;
        if !decoded.starts_with('/') {
            return None;
        }
        if decoded.split('/').any(|component| component == "..") {
            return None;
        }
        Some(Self(decoded))
    }

    /// The decoded path the URI named.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Decodes percent escapes, refusing a malformed escape or an encoded NUL.
fn percent_decode(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = if bytes[index] == b'%' {
            let digits = encoded.get(index + 1..index + 3)?;
            if !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
                return None;
            }
            index += 3;
            u8::from_str_radix(digits, 16).ok()?
        } else {
            index += 1;
            bytes[index - 1]
        };
        if byte == 0 {
            return None;
        }
        out.push(byte);
    }
    String::from_utf8(out).ok()
}

/// Where a resource URI really leads, when it leads to a local file.
///
/// `None` when the URI does not name one, and when it names one the host
/// cannot resolve. Resolution follows symlinks, so the target recorded is the
/// file the permission boundary would be asked about rather than the name the
/// editor happened to send.
pub async fn local_file_target_path(files: &dyn FileSystem, uri_text: &str) -> Option<String> {
    let candidate = LocalFileUriPath::parse(uri_text)?;
    let resolved = files.canonicalize(Path::new(candidate.as_str())).await.ok()?;
    resolved.to_str().map(str::to_owned)
}

/// A `session/prompt` frame, read.
#[derive(Debug, Default)]
pub struct ParsedPromptInput {
    /// Everything the blocks said, as one message for the model.
    pub text: String,
    /// Whether the client asked to carry on an interrupted recovery.
    pub continue_recovery: bool,
    /// Whether the resuming host holds none of the turn's earlier output, so
    /// a saved reply is sent as text again.
    pub fresh_output: bool,
    /// The local files this turn is about.
    pub targets: Vec<ApplicableTarget>,
    /// What was attached and will not be read, and why.
    pub omissions: Vec<ContextOmissionInput>,
    /// How much more was left out than [`Self::omissions`] names.
    pub omission_summary: Option<ContextOmissionSummary>,
    /// Images decoded from blocks but not yet snapshotted.
    pub pending_images: Vec<PendingPromptImage>,
    /// Images captured for this turn.
    pub images: Vec<ImageAttachment>,
    /// When set, snapshots are kept after the turn ends.
    retain_image_snapshots: bool,
    /// Where captured snapshots live, for cleanup when they are not retained.
    snapshot_dir: Option<SnapshotDirectory>,
}

impl ParsedPromptInput {
    /// A prompt that said nothing, with the recovery flag it still carried.
    fn empty(continue_recovery: bool, fresh_output: bool) -> Self {
        Self {
            continue_recovery,
            fresh_output,
            ..Self::default()
        }
    }

    /// Snapshots every pending image under `snapshots`.
    ///
    /// Only a failure nobody has words for aborts the whole capture, after the snapshots taken
    /// before it are let go of.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotFailureError`] when a snapshot fails in a way nobody has
    /// words for.
    pub async fn capture_images(&mut self, snapshots: SnapshotDirectory) -> Result<(), SnapshotFailureError> {
        if self.pending_images.is_empty() {
            return Ok(());
        }
        let budget = CaptureBudget::unbounded();
        let mut captured = Vec::with_capacity(self.pending_images.len());
        for pending in &self.pending_images {
            let mut attachment = ImageAttachment {
                id: pending.id,
                path: format!("inline://image-{}", pending.id),
                media_type: pending.media_type.clone(),
                snapshot_path: None,
                snapshot_sha256: None,
            };
            match snapshots.capture_bytes(&mut attachment, &pending.bytes, &budget).await {
                Ok(()) => captured.push(attachment),
                Err(failure) if capture_rejection_notice(&failure).is_some() => {
                    self.omissions.push(ContextOmissionInput {
                        source: image_placeholder_source(pending.id),
                        reason: image_omission_reason(&failure),
                    });
                }
                Err(failure) => {
                    snapshots.discard_snapshots(&mut captured).await;
                    return Err(failure);
                }
            }
        }
        self.images = captured;
        self.pending_images.clear();
        self.snapshot_dir = Some(snapshots);
        Ok(())
    }

    /// Keeps captured snapshots when the turn finishes.
    pub fn retain_image_snapshots(&mut self) {
        self.retain_image_snapshots = true;
    }

    /// Deletes snapshots that were captured but not retained.
    pub async fn discard_unretained_snapshots(&mut self) {
        if self.retain_image_snapshots {
            return;
        }
        let Some(dir) = self.snapshot_dir.take() else {
            return;
        };
        dir.discard_snapshots(&mut self.images).await;
    }

    /// Reads the snapshots the conversation shows and fits them to
    /// `limits`, for the provider request, and returns the attachments the
    /// prompt still carries.
    ///
    /// An image too large for `limits` goes out downscaled; one of the
    /// prompt's that cannot be fit at all is left out, and [`Self::text`]
    /// says so, so the turn still runs with everything else it was given.
    /// [`Self::images`] keeps every captured attachment either way, since it
    /// is what decides which snapshots are discarded or retained once the
    /// turn ends.
    ///
    /// An earlier turn's image whose snapshot can no longer be read is left
    /// without bytes rather than failing a prompt that may not need it.
    ///
    /// # Errors
    ///
    /// Returns [`PromptImagesStopped`] when one of the prompt's snapshots
    /// cannot be verified, the turn is cancelled first, or admission stops
    /// without answering.
    pub async fn admitted_images(
        &mut self,
        conversation: ConversationImages<'_>,
        limits: ProviderImageLimits,
        cancel: &CancelToken,
    ) -> Result<Vec<ImageAttachment>, PromptImagesStopped> {
        let ConversationImages {
            earlier,
            earlier_snapshots,
            held,
        } = conversation;
        let earlier_images = || {
            earlier
                .iter()
                .filter_map(HistoryTurn::user)
                .filter(|user| !user.images.is_empty())
        };
        held.retain(|attachment| earlier_images().any(|user| user.images.contains(attachment)));
        let budget = CaptureBudget::unbounded().cancelled_by(cancel.clone());
        if let Some(snapshots) = earlier_snapshots {
            for user in earlier_images() {
                if user
                    .images
                    .iter()
                    .all(|attachment| held.for_attachment(attachment).is_some())
                {
                    continue;
                }
                let mut shown = [Message::User {
                    content: String::new(),
                    images: user.images.clone(),
                }];
                match fit(snapshots, &mut shown, &budget, limits, cancel).await {
                    Ok(fitted) => held.absorb(fitted),
                    Err(PromptImagesStopped::Unreadable(_)) => {}
                    Err(stopped) => return Err(stopped),
                }
            }
        }

        if self.images.is_empty() {
            return Ok(Vec::new());
        }
        let Some(snapshots) = self.snapshot_dir.as_ref() else {
            return Ok(Vec::new());
        };
        let mut prompt = [Message::User {
            content: self.text.clone(),
            images: self.images.clone(),
        }];
        held.absorb(fit(snapshots, &mut prompt, &budget, limits, cancel).await?);
        let [Message::User { content, images }] = prompt else {
            return Ok(Vec::new());
        };
        self.text = content;
        Ok(images)
    }
}

/// What a prompt's images are fitted alongside.
pub struct ConversationImages<'a> {
    /// The turns the prompt follows, whose images the request shows again.
    pub earlier: &'a [HistoryTurn],
    /// Where those turns' snapshots live, when the session keeps them.
    pub earlier_snapshots: Option<&'a SnapshotDirectory>,
    /// The bytes already fitted, which this adds to and prunes to the
    /// conversation.
    pub held: &'a mut VerifiedAttachments,
}

async fn fit(
    snapshots: &SnapshotDirectory,
    messages: &mut [Message],
    budget: &CaptureBudget,
    limits: ProviderImageLimits,
    cancel: &CancelToken,
) -> Result<VerifiedAttachments, PromptImagesStopped> {
    let loaded = match load_turn_images(snapshots, messages, budget).await {
        Ok(loaded) => loaded,
        Err(SnapshotFailureError::Abandoned(CaptureAbandonedError::Cancelled)) => {
            return Err(PromptImagesStopped::Cancelled);
        }
        Err(failure) => return Err(PromptImagesStopped::Unreadable(failure)),
    };
    match admit_off_thread(loaded, limits, cancel).await {
        AdmissionOutcome::Admitted(admitted) => Ok(admitted.write_onto(messages)),
        AdmissionOutcome::Cancelled => Err(PromptImagesStopped::Cancelled),
        AdmissionOutcome::WorkerLost => Err(PromptImagesStopped::AdmissionLost),
    }
}

/// Why a prompt's images did not reach the provider request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptImagesStopped {
    /// A snapshot could not be read back or verified.
    Unreadable(SnapshotFailureError),
    /// The turn was cancelled before its images were ready.
    Cancelled,
    /// Fitting the images to the provider stopped without answering.
    AdmissionLost,
}

/// Reads the `params` of a `session/prompt` request as a version 1 client
/// writes them.
pub async fn parse_prompt_input(
    files: &dyn FileSystem,
    params: Option<&serde_json::Value>,
) -> Result<ParsedPromptInput, PromptInputFailure> {
    parse_prompt_input_with_first_image_id(ProtocolVersion::V1, files, params, 1).await
}

/// Reads the `params` of a `session/prompt` request from a client speaking
/// `version`, numbering images from `first_image_id`.
///
/// # Errors
///
/// [`PromptInputFailure`] when an image block is malformed or too large, when
/// the blocks say nothing but whitespace or there are none (unless the prompt
/// continues a recovery), and for a version 2 prompt with a block of a type
/// this agent did not advertise.
pub async fn parse_prompt_input_with_first_image_id(
    version: ProtocolVersion,
    files: &dyn FileSystem,
    params: Option<&serde_json::Value>,
    first_image_id: usize,
) -> Result<ParsedPromptInput, PromptInputFailure> {
    if first_image_id == 0 {
        return Err(PromptInputFailure::InvalidPromptImage);
    }
    // The images are read, and refused, as the blocks are read below.
    check_prompt_shape(version, params)?;
    let extension_flag = |member| {
        crate::wire::trogonai::meta_field(params, member)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    let continue_recovery = extension_flag("continueRecovery");
    let fresh_output = extension_flag("freshOutput");

    let Some(blocks) = prompt_blocks(params).filter(|blocks| !blocks.is_empty()) else {
        // Only a recovery gets here: it carries on a turn that is already
        // open, so it has nothing new to say.
        return Ok(ParsedPromptInput::empty(continue_recovery, fresh_output));
    };

    let mut text = String::new();
    let mut targets: Vec<ApplicableTarget> = Vec::new();
    let mut omissions: Vec<ContextOmissionInput> = Vec::new();
    let mut omission_summary = ContextOmissionSummaryBuilder::new();
    let mut pending_images: Vec<PendingPromptImage> = Vec::new();

    for block in blocks {
        let Some(kind) = block.get("type").and_then(serde_json::Value::as_str) else {
            continue;
        };
        match kind {
            "text" => {
                if let Some(said) = block.get("text").and_then(serde_json::Value::as_str) {
                    begin_block(&mut text);
                    text.push_str(said);
                }
            }
            "image" => {
                let (media_type, decoded) = read_image_block(block)?;
                let image_id = first_image_id
                    .checked_add(pending_images.len())
                    .ok_or(PromptInputFailure::InvalidPromptImage)?;
                begin_block(&mut text);
                text.push_str(&image_placeholder(image_id));
                pending_images.push(PendingPromptImage {
                    id: image_id,
                    bytes: decoded,
                    media_type: media_type.to_owned(),
                });
            }
            "resource" => {
                let Some(resource) = block.get("resource").filter(|value| value.is_object()) else {
                    continue;
                };
                let uri = resource
                    .get("uri")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if !uri.is_empty() {
                    match local_file_target_path(files, uri).await {
                        Some(path) => targets.push(ApplicableTarget {
                            path,
                            kind: TargetEntryKind::File,
                        }),
                        None => record_omission(&mut omissions, &mut omission_summary, uri),
                    }
                }
                if let Some(said) = resource.get("text").and_then(serde_json::Value::as_str) {
                    begin_block(&mut text);
                    if !uri.is_empty() {
                        text.push_str("File: ");
                        text.push_str(uri);
                        text.push('\n');
                    }
                    text.push_str(said);
                }
            }
            // A link names a resource without carrying it. ACP v1 requires every
            // agent to accept one in a prompt, so it is read like an embedded
            // resource with no body: the model is told what was pointed at, and
            // a local file is a target the same way.
            "resource_link" => {
                let uri = block.get("uri").and_then(serde_json::Value::as_str).unwrap_or_default();
                if uri.is_empty() {
                    continue;
                }
                match local_file_target_path(files, uri).await {
                    Some(path) => targets.push(ApplicableTarget {
                        path,
                        kind: TargetEntryKind::File,
                    }),
                    None => record_omission(&mut omissions, &mut omission_summary, uri),
                }
                begin_block(&mut text);
                text.push_str("File: ");
                text.push_str(uri);
                if let Some(description) = block
                    .get("description")
                    .and_then(serde_json::Value::as_str)
                    .filter(|description| !description.is_empty())
                {
                    text.push('\n');
                    text.push_str(description);
                }
            }
            _ => {}
        }
    }

    Ok(ParsedPromptInput {
        text,
        continue_recovery,
        fresh_output,
        targets,
        omissions,
        omission_summary: omission_summary.finish(),
        pending_images,
        ..ParsedPromptInput::default()
    })
}

fn prompt_blocks(params: Option<&serde_json::Value>) -> Option<&Vec<serde_json::Value>> {
    params?.get("prompt")?.as_array()
}

/// Refuses a prompt the model should never see, from `params` alone.
///
/// Every refusal that needs no file access or session state is made here: a
/// prompt with no block (unless it asks to carry on an open recovery, which
/// has nothing new to say), a version 2 block of a type this agent did not
/// advertise, an image block that is malformed or too large, and a prompt of
/// nothing but whitespace. An empty list, a missing one and one that is not a
/// list would all read as an empty message, start a turn on nothing and leave
/// the model to pick a task of its own.
///
/// The server calls it before it admits the operation or journals the input,
/// so a refused prompt leaves no trace. [`parse_prompt_input_with_first_image_id`]
/// refuses the same prompts for callers that never pass through the server.
///
/// # Errors
///
/// Those of [`check_prompt_shape`], and [`PromptInputFailure::InvalidPromptImage`]
/// and [`PromptInputFailure::ImageTooLarge`] for a bad image.
pub(crate) fn check_prompt_input(
    version: ProtocolVersion,
    params: Option<&serde_json::Value>,
) -> Result<(), PromptInputFailure> {
    check_prompt_shape(version, params)?;
    for block in prompt_blocks(params).into_iter().flatten() {
        if block.get("type").and_then(serde_json::Value::as_str) == Some("image") {
            read_image_block(block)?;
        }
    }
    Ok(())
}

/// The refusals that cost nothing to make: a prompt with no block (unless it
/// carries on a recovery), a version 2 block of an unadvertised type, and a
/// prompt that says nothing but whitespace. An image block counts as saying
/// something here; its bytes are checked by [`check_prompt_input`].
///
/// # Errors
///
/// [`PromptInputFailure::EmptyPrompt`] for a version 2 prompt with no block,
/// [`PromptInputFailure::UnadvertisedContent`] for a version 2 block of an
/// unknown type, and [`PromptInputFailure::BlankPrompt`] for a version 1
/// prompt with no block or a prompt that says nothing but whitespace.
fn check_prompt_shape(version: ProtocolVersion, params: Option<&serde_json::Value>) -> Result<(), PromptInputFailure> {
    if version == ProtocolVersion::V2 {
        check_v2_content(params)?;
    }
    let recovery = crate::wire::trogonai::meta_field(params, "continueRecovery")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let Some(blocks) = prompt_blocks(params).filter(|blocks| !blocks.is_empty()) else {
        if recovery {
            return Ok(());
        }
        return Err(match version {
            ProtocolVersion::V1 => PromptInputFailure::BlankPrompt,
            ProtocolVersion::V2 => PromptInputFailure::EmptyPrompt,
        });
    };
    // A file or link with a URI is read as a target or an omission, so it
    // is something to say whatever the text beside it holds.
    let mut says_something = false;
    for block in blocks {
        match block.get("type").and_then(serde_json::Value::as_str) {
            Some("text") => {
                says_something |= block
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty());
            }
            Some("image") => says_something = true,
            Some("resource") => {
                if let Some(resource) = block.get("resource").filter(|value| value.is_object()) {
                    let field = |member| resource.get(member).and_then(serde_json::Value::as_str);
                    says_something |= field("uri").is_some_and(|uri| !uri.is_empty())
                        || field("text").is_some_and(|text| !text.trim().is_empty());
                }
            }
            Some("resource_link") => {
                says_something |= block
                    .get("uri")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|uri| !uri.is_empty());
            }
            _ => {}
        }
    }
    if recovery || says_something {
        Ok(())
    } else {
        Err(PromptInputFailure::BlankPrompt)
    }
}

/// Reads an image block's media type and bytes, refusing one that is
/// malformed, empty, not canonical base64 or over the size limit.
fn read_image_block(block: &serde_json::Value) -> Result<(&str, Vec<u8>), PromptInputFailure> {
    let Some(data) = block.get("data").and_then(serde_json::Value::as_str) else {
        return Err(PromptInputFailure::InvalidPromptImage);
    };
    let Some(media_type) = block.get("mimeType").and_then(serde_json::Value::as_str) else {
        return Err(PromptInputFailure::InvalidPromptImage);
    };
    if media_type.is_empty() {
        return Err(PromptInputFailure::InvalidPromptImage);
    }
    let decoded = base64::decode(data).map_err(|_| PromptInputFailure::InvalidPromptImage)?;
    if decoded.is_empty() {
        return Err(PromptInputFailure::InvalidPromptImage);
    }
    if decoded.len() > MAX_IMAGE_BYTES {
        return Err(PromptInputFailure::ImageTooLarge);
    }
    if base64::encode(&decoded) != data {
        return Err(PromptInputFailure::InvalidPromptImage);
    }
    Ok((media_type, decoded))
}

/// What version 2 refuses that version 1 skips: a prompt with no block, and
/// a block of a type this agent did not advertise.
///
/// Every `initialize` advertises images and embedded resources, and text and
/// resource links need no capability, so those four are the types read. An
/// unknown type, audio among them, is refused rather than dropped: a version
/// 2 client is told the prompt was not read as sent.
fn check_v2_content(params: Option<&serde_json::Value>) -> Result<(), PromptInputFailure> {
    let blocks = params
        .and_then(|params| params.get("prompt"))
        .and_then(serde_json::Value::as_array)
        .filter(|blocks| !blocks.is_empty())
        .ok_or(PromptInputFailure::EmptyPrompt)?;
    for block in blocks {
        match block.get("type").and_then(serde_json::Value::as_str) {
            Some("text" | "image" | "resource" | "resource_link") => {}
            _ => return Err(PromptInputFailure::UnadvertisedContent),
        }
    }
    Ok(())
}

/// Separates what the next block says from what earlier blocks said.
fn begin_block(text: &mut String) {
    if !text.is_empty() {
        text.push('\n');
    }
}

/// Names a withheld pending image the way a person would recognise it.
fn image_placeholder_source(id: usize) -> String {
    image_placeholder(id)
}

/// The omission reason an image's survivable capture failure is told as.
const fn image_omission_reason(failure: &SnapshotFailureError) -> OmissionReason {
    match failure {
        SnapshotFailureError::TooLarge => OmissionReason::Oversized,
        _ => OmissionReason::Unreadable,
    }
}

/// Records that `uri` will not be read, keeping only a count past the cap.
///
/// The duplicate check reads the records rather than the summary, so a URI attached twice past
/// the cap is counted neither time.
fn record_omission(omissions: &mut Vec<ContextOmissionInput>, summary: &mut ContextOmissionSummaryBuilder, uri: &str) {
    if omissions
        .iter()
        .any(|omission| omission.reason == OmissionReason::UnsafeTarget && omission.source == uri)
    {
        return;
    }
    if omissions.len() < ProviderLimits::PROJECT_OMISSION_RECORDS {
        omissions.push(ContextOmissionInput {
            source: uri.to_owned(),
            reason: OmissionReason::UnsafeTarget,
        });
    } else {
        summary.add(uri, OmissionReason::UnsafeTarget);
    }
}

#[cfg(test)]
mod tests;
