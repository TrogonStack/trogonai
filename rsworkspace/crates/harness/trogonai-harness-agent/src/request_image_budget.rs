//! Keeps the images every request re-sends under the provider's limits.

use std::fmt::Write as _;

use trogonai_harness_contracts::ProviderError;
use trogonai_harness_contracts::provider::VerifiedAttachments;
use trogonai_harness_images::{ImageProviderFamily, ProviderImageLimits, family_for_model, family_for_provider};
use trogonai_harness_types::{ImageAttachment, Message, ModelId, ProviderId};

use crate::network_record::failure_kind_from_provider_error;
use crate::provider_stream_failure::ProviderStreamFailureKind;

use crate::constants::{DEFAULT_MAX_REQUEST_IMAGES, NOTICE_RESERVE_BYTES, WRITE_CANNOT_FAIL};

/// The largest serialized request body a route is trusted to accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RequestByteLimit(usize);

impl RequestByteLimit {
    /// Claude routes reject request bodies over 32 MiB, the strictest limit
    /// measured through AI Gateway. Gemini and OpenAI routes accept larger ones.
    pub const DEFAULT: Self = Self(30 * 1024 * 1024);

    /// A limit of `bytes`.
    #[must_use]
    pub const fn new(bytes: usize) -> Self {
        Self(bytes)
    }

    /// The limit, in serialized bytes.
    #[must_use]
    pub const fn bytes(self) -> usize {
        self.0
    }

    /// The limit the next request must fit after a body of `rejected_bytes`
    /// was refused as too large.
    #[must_use]
    pub const fn below_rejected(rejected_bytes: usize) -> Self {
        Self(rejected_bytes / 4 * 3)
    }
}

/// What one request may carry before its oldest images are left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestImageLimits {
    /// The largest body the route accepts.
    pub max_request_bytes: RequestByteLimit,
    /// The most images the destination vendor accepts in one request.
    pub max_images: usize,
}

impl RequestImageLimits {
    /// The limits for a request to `model` through `provider`, with whatever
    /// lower body limit an earlier rejection taught this turn.
    ///
    /// The model slug names its vendor more often than the route does, so it
    /// is asked first. A vendor neither names falls back to the strictest
    /// documented count rather than to the capture floor, which bounds what a
    /// single tool call may produce, not what a whole conversation may carry.
    #[must_use]
    pub fn for_route(provider: &ProviderId, model: &ModelId, learned: Option<RequestByteLimit>) -> Self {
        let family = match family_for_model(model.as_str()) {
            ImageProviderFamily::Unknown => family_for_provider(provider),
            family => family,
        };
        let max_images = match family {
            ImageProviderFamily::Unknown => DEFAULT_MAX_REQUEST_IMAGES,
            family => ProviderImageLimits::for_family(family).max_images_per_request,
        };
        Self {
            max_request_bytes: learned.map_or(RequestByteLimit::DEFAULT, |limit| limit.min(RequestByteLimit::DEFAULT)),
            max_images,
        }
    }
}

/// How many of the oldest images must leave a request of `request_bytes` for
/// it to fit `limits`.
///
/// `image_bytes` holds each image's serialized size, oldest first. Every image
/// leaves when the request does not fit even without them.
#[must_use]
pub fn oldest_images_to_withhold(image_bytes: &[usize], request_bytes: usize, limits: RequestImageLimits) -> usize {
    let mut bytes = request_bytes;
    for (withheld, size) in image_bytes.iter().enumerate() {
        if image_bytes.len() - withheld <= limits.max_images && bytes <= limits.max_request_bytes.bytes() {
            return withheld;
        }
        bytes = bytes.saturating_sub(*size).saturating_add(NOTICE_RESERVE_BYTES);
    }
    image_bytes.len()
}

/// How many images `messages` hand the provider.
#[must_use]
pub fn request_image_count(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| match message {
            Message::User { images, .. } => images.len(),
            Message::ToolResult {
                memory: Some(memory), ..
            } => memory.images().len(),
            Message::ExternalObservation { .. }
            | Message::ContextNote { .. }
            | Message::ContextSnapshot { .. }
            | Message::System { .. }
            | Message::PermissionFeedback { .. }
            | Message::Assistant { .. }
            | Message::ToolResult { memory: None, .. } => 0,
        })
        .sum()
}

/// A request's messages with its oldest images left out.
#[derive(Debug, Clone, PartialEq)]
pub struct WithheldImages {
    messages: Vec<Message>,
    withheld: usize,
}

impl WithheldImages {
    /// How many images were left out.
    #[must_use]
    pub const fn withheld(&self) -> usize {
        self.withheld
    }

    /// The messages the smaller request carries.
    #[must_use]
    pub fn into_messages(self) -> Vec<Message> {
        self.messages
    }
}

/// Leaves the oldest images out of a request whose serialized size is
/// `request_bytes` until it fits `limits`.
///
/// `None` when the request already fits. An attachment whose bytes are not
/// held cannot be serialized either, so it costs nothing but still counts
/// toward the image limit. `tool_text_limit` bounds a tool result's text once
/// its note is added.
#[must_use]
pub fn withhold_oldest_images(
    messages: &[Message],
    attachments: &VerifiedAttachments,
    request_bytes: usize,
    limits: RequestImageLimits,
    tool_text_limit: usize,
) -> Option<WithheldImages> {
    let sizes = request_image_sizes(messages, attachments);
    let withheld = oldest_images_to_withhold(&sizes, request_bytes, limits);
    withhold_image_count(messages, withheld, tool_text_limit)
}

/// Projects an explicit oldest-image prefix without changing the source messages.
#[must_use]
pub fn withhold_image_count(messages: &[Message], withheld: usize, tool_text_limit: usize) -> Option<WithheldImages> {
    let withheld = withheld.min(request_image_count(messages));
    if withheld == 0 {
        return None;
    }

    let mut projected = messages.to_vec();
    let mut remaining = withheld;
    for message in &mut projected {
        if remaining == 0 {
            break;
        }
        match message {
            Message::User { content, images, .. } if !images.is_empty() => {
                let count = remaining.min(images.len());
                let mut notice = String::new();
                for image in images.drain(..count) {
                    write_attachment_notice(&mut notice, &image);
                }
                content.insert_str(0, &notice);
                remaining -= count;
            }
            Message::ToolResult {
                content,
                memory: Some(memory),
                ..
            } if memory.has_images() => {
                let count = remaining.min(memory.images().len());
                let notice = tool_images_notice(count, memory.image_handle());
                let notice = trogonai_harness_text::prefix_by_bytes(&notice, tool_text_limit);
                let retained =
                    trogonai_harness_text::prefix_by_bytes(content, tool_text_limit.saturating_sub(notice.len()));
                let truncated = retained.len() < content.len();
                *content = format!("{notice}{retained}");
                let kept = memory.images()[count..].to_vec();
                let carrying = memory.clone().carrying(kept);
                *memory = if truncated {
                    carrying.marking_truncated()
                } else {
                    carrying
                };
                remaining -= count;
            }
            _ => {}
        }
    }
    Some(WithheldImages {
        messages: projected,
        withheld,
    })
}

/// Leaves out the oldest images whose serialized sizes alone already exceed
/// what any request is fit to, before a body is built.
///
/// The images' summed size is a lower bound of the body, so this never leaves
/// out an image the exact fit would keep. The bound is the larger of the
/// default and `limits`, so a lowered limit still waits for the exact fit.
#[must_use]
pub fn withhold_images_past_limit(
    messages: &[Message],
    attachments: &VerifiedAttachments,
    limits: RequestImageLimits,
    tool_text_limit: usize,
) -> Option<WithheldImages> {
    let lower_bound: usize = messages
        .iter()
        .flat_map(|message| image_sizes(message, attachments))
        .sum();
    let bound = RequestImageLimits {
        max_request_bytes: limits.max_request_bytes.max(RequestByteLimit::DEFAULT),
        ..limits
    };
    withhold_oldest_images(messages, attachments, lower_bound, bound, tool_text_limit)
}

/// Serialized payload sizes in the same oldest-first order as image projection.
#[must_use]
pub fn request_image_sizes(messages: &[Message], attachments: &VerifiedAttachments) -> Vec<usize> {
    messages
        .iter()
        .flat_map(|message| image_sizes(message, attachments))
        .collect()
}

/// Rounds a required prefix cut to stable image blocks while retaining the newest block.
#[must_use]
pub fn image_block_cut(sizes: &[usize], minimal: usize, limits: RequestImageLimits) -> usize {
    if minimal == 0 || minimal >= sizes.len() {
        return minimal;
    }
    let block_images = (limits.max_images / 4).max(1);
    let block_bytes = (limits.max_request_bytes.bytes() / 4).max(1);
    let mut count = 0;
    let mut bytes = 0usize;
    for (index, size) in sizes.iter().enumerate() {
        count += 1;
        bytes = bytes.saturating_add(*size);
        if count < block_images && bytes < block_bytes {
            continue;
        }
        let end = index + 1;
        if end >= sizes.len() {
            return minimal;
        }
        if end >= minimal {
            return end;
        }
        count = 0;
        bytes = 0;
    }
    minimal
}

fn image_sizes(message: &Message, attachments: &VerifiedAttachments) -> Vec<usize> {
    match message {
        Message::User { images, .. } => images
            .iter()
            .map(|image| {
                attachments
                    .for_attachment(image)
                    .map_or(0, |snapshot| encoded_len(snapshot.bytes().len()))
            })
            .collect(),
        Message::ToolResult {
            memory: Some(memory), ..
        } => memory.images().iter().map(|image| image.data.len()).collect(),
        Message::ExternalObservation { .. }
        | Message::ContextNote { .. }
        | Message::ContextSnapshot { .. }
        | Message::System { .. }
        | Message::PermissionFeedback { .. }
        | Message::Assistant { .. }
        | Message::ToolResult { memory: None, .. } => Vec::new(),
    }
}

const fn encoded_len(raw_bytes: usize) -> usize {
    raw_bytes.div_ceil(3).saturating_mul(4)
}

fn write_attachment_notice(out: &mut String, image: &ImageAttachment) {
    write!(
        out,
        "[Image #{} not sent to keep the request under the provider's size limit.",
        image.id
    )
    .expect(WRITE_CANNOT_FAIL);
    if let Some(path) = &image.snapshot_path {
        write!(out, " The original is saved at {path}; read_file it to see it again.").expect(WRITE_CANNOT_FAIL);
    }
    out.push_str("]\n");
}

fn tool_images_notice(count: usize, handle: Option<&str>) -> String {
    let subject = if count == 1 {
        "1 image".to_owned()
    } else {
        format!("{count} images")
    };
    match handle {
        Some(handle) => {
            let object = if count == 1 { "it" } else { "them" };
            format!(
                "[{subject} from this result not sent to keep the request under the provider's size limit. Use read_tool_result with handle {handle} to load {object} again.]\n"
            )
        }
        None => format!("[{subject} from this result not sent to keep the request under the provider's size limit.]\n"),
    }
}

/// What a refused request carried, read when deciding whether to ask again
/// with fewer images.
#[derive(Debug, Clone, Copy)]
pub struct RejectedRequest {
    /// How many images the refused request handed the provider.
    pub images_sent: usize,
    /// The refused body's serialized size, when it could be built.
    pub serialized_bytes: Option<usize>,
    /// Whether asking again cannot repeat anything the person already saw.
    pub replay_safe: bool,
    /// Whether the person stopped the turn.
    pub cancelled: bool,
}

/// The size retries a turn spends leaving out images instead of history.
#[derive(Debug, Default)]
pub struct RequestSizeRetry {
    images_last_refused: Option<usize>,
}

impl RequestSizeRetry {
    /// The lower limit the next request must fit, when a size rejection is
    /// answered by leaving out more of the oldest images.
    ///
    /// Retries continue while each refused request carried fewer images than
    /// the one refused before it. A rejection whose request carried no images,
    /// or that cannot be replayed, or that left out no image the last retry
    /// still carried, is left to the overflow recovery that sheds history.
    pub fn lowered_for(&mut self, error: &ProviderError, rejected: RejectedRequest) -> Option<RequestByteLimit> {
        if rejected.cancelled
            || !rejected.replay_safe
            || rejected.images_sent == 0
            || self
                .images_last_refused
                .is_some_and(|last| rejected.images_sent >= last)
            || failure_kind_from_provider_error(error) != ProviderStreamFailureKind::RequestTooLarge
        {
            return None;
        }
        let rejected_bytes = rejected.serialized_bytes?;
        self.images_last_refused = Some(rejected.images_sent);
        Some(RequestByteLimit::below_rejected(rejected_bytes))
    }

    /// Forgets the last refusal once the history was rewritten, so a shorter
    /// history is not compared with an image count from the old one.
    pub fn restart(&mut self) {
        self.images_last_refused = None;
    }
}

#[cfg(test)]
mod tests;
