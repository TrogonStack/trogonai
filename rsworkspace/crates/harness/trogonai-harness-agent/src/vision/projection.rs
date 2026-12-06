//! What the provider is shown, on each of the two routes.
//!
//! Neither projection touches canonical history. Both build a view of it, and
//! the view is what the request carries.

use std::fmt::Write as _;

use trogonai_harness_contracts::failure::is_execution_failure;
use trogonai_harness_gateway::capabilities::ImageInputSupport;
use trogonai_harness_images::{image_attachments_sorted_by_id, write_image_placeholder};
use trogonai_harness_types::{ImageAttachment, Message};

use trogonai_harness_contracts::provider::VisionMode;

use super::pending::VisionRoute;
use super::result::NATIVE_ROUTE_UNAVAILABLE_MESSAGE;

use crate::vision::constants::{VISION_TOOL_NAME, WRITE_CANNOT_FAIL};

/// Why a catalog cannot be projected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProjectionError {
    /// An attachment carried no assigned id, so nothing can refer to it.
    #[error("an image in the catalog has no assigned id")]
    InvalidImageId,
    /// The catalog is not ordered by ascending unique id.
    #[error("the image catalog is not ordered by ascending unique id")]
    InvalidImageCatalog,
}

/// Why a text-only projection cannot be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProjectTextOnlyError {
    /// The catalog cannot be projected.
    #[error(transparent)]
    Catalog(#[from] ProjectionError),
    /// The named index is not a user prompt, so there is nothing to attach the
    /// reference list to.
    #[error("the current message is not a user prompt")]
    MissingUserMessage,
}

/// Lists the images this turn offers, by id and nothing else.
///
/// No path appears here. A path in the prompt would be a path the model can
/// quote back, and the whole point of the id is that it is only meaningful
/// inside the turn that assigned it.
///
/// # Errors
///
/// Returns [`ProjectionError`] for an unordered catalog or an unassigned id.
pub fn project_image_references(catalog: &[ImageAttachment]) -> Result<String, ProjectionError> {
    if !image_attachments_sorted_by_id(catalog) {
        return Err(ProjectionError::InvalidImageCatalog);
    }

    let mut out = String::from("<available_images>");
    for attachment in catalog {
        if attachment.id == 0 {
            return Err(ProjectionError::InvalidImageId);
        }
        out.push('\n');
        write_image_placeholder(&mut out, attachment.id).expect(WRITE_CANNOT_FAIL);
    }
    if !catalog.is_empty() {
        out.push('\n');
    }
    out.push_str("</available_images>");
    Ok(out)
}

/// Why a request cannot be projected at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RequestProjectionError {
    /// The explicitly requested premium tier cannot be admitted.
    #[error(transparent)]
    PremiumLatency(#[from] trogonai_harness_gateway::premium_latency::PremiumLatencyError),
    /// The turn has images to show and no catalog saying which they are.
    #[error("a turn with images has no authorized image catalog")]
    MissingAuthorizedImageCatalog,
    /// The text-only view could not be built.
    #[error(transparent)]
    TextOnly(#[from] ProjectTextOnlyError),
}

/// What a step knows when it decides how to show the model its images.
#[derive(Debug, Clone, Copy)]
pub struct RequestProjectionInput<'input> {
    /// The messages as they stand, before anything is projected.
    pub messages: &'input [Message],
    /// Where the prompt this request answers sits among them.
    pub current_user_message_index: usize,
    /// The images this turn is allowed to show.
    pub authorized_image_catalog: &'input [ImageAttachment],
    /// Whether the prompt itself attached anything.
    pub prompt_has_attachments: bool,
    /// Whether the model still owes some of them a look.
    pub images_pending: bool,
    /// What the provider has confirmed about native image support.
    pub provider_image_support: ImageInputSupport,
    /// Maximum text bytes retained in each projected tool result.
    pub tool_result_text_limit: usize,
    /// Whether a Vision tool is registered at all.
    pub vision_tool_registered: bool,
    /// Whether this request offers the model no tools, so it can call no
    /// Vision tool either: recovery's last word, or a step-limit wrap-up.
    pub withholds_tools: bool,
}

/// What one request is showing the model, and how it is showing it.
///
/// All three answers are settled together here, by the decision that has all three in hand.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedRequest {
    messages: Vec<Message>,
    route: VisionRoute,
    mode: VisionMode,
}

impl ProjectedRequest {
    /// The messages the request carries.
    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// How the images are reaching the model.
    #[must_use]
    pub const fn route(&self) -> VisionRoute {
        self.route
    }

    /// What the request asks of the Vision tool.
    #[must_use]
    pub const fn mode(&self) -> VisionMode {
        self.mode
    }

    /// The messages, released from the projection.
    #[must_use]
    pub fn into_messages(self) -> Vec<Message> {
        self.messages
    }
}

/// Decides how this request shows the model whatever images the turn has.
///
/// A turn with no images at all is left exactly as written. A provider that
/// takes image bytes is handed them. Anything else goes out as ids, and the
/// model is asked to call Vision to look.
///
/// A step that is recovery's last word asks for nothing either way. The
/// reference decides the mode twice, and its second decision does not look at
/// whether tools are allowed, so a final response with an unlooked-at image
/// re-adds the Vision tool to a request whose registry it has already emptied
/// and fails to build at all.
///
/// # Errors
///
/// [`RequestProjectionError`] when a turn with images has no catalog naming
/// them, or when the text-only view cannot be built.
pub fn project_request(input: RequestProjectionInput<'_>) -> Result<ProjectedRequest, RequestProjectionError> {
    let asks_for_vision = !input.withholds_tools && input.vision_tool_registered;
    let native = |messages: Vec<Message>| ProjectedRequest {
        messages,
        route: VisionRoute::NativeImages,
        mode: if asks_for_vision {
            VisionMode::Optional
        } else {
            VisionMode::Unavailable
        },
    };
    let has_tool_images = input.messages.iter().any(|message| {
        message
            .memory()
            .is_some_and(trogonai_harness_types::memory::ToolResultMemory::has_images)
    });
    if input.authorized_image_catalog.is_empty() && !input.prompt_has_attachments && !has_tool_images {
        return Ok(native(input.messages.to_vec()));
    }
    if input.provider_image_support == ImageInputSupport::Native {
        let mut messages = project_native_messages(input.messages, input.current_user_message_index);
        project_tool_images(
            &mut messages,
            input.provider_image_support,
            input.tool_result_text_limit,
        );
        return Ok(native(messages));
    }
    if input.authorized_image_catalog.is_empty() && input.prompt_has_attachments {
        return Err(RequestProjectionError::MissingAuthorizedImageCatalog);
    }
    let mut messages = project_text_only_messages(
        input.messages,
        input.current_user_message_index,
        input.authorized_image_catalog,
    )?;
    project_tool_images(
        &mut messages,
        input.provider_image_support,
        input.tool_result_text_limit,
    );
    Ok(ProjectedRequest {
        messages,
        route: VisionRoute::TextOnly,
        mode: if asks_for_vision && input.images_pending {
            VisionMode::Required
        } else if asks_for_vision {
            VisionMode::Optional
        } else {
            VisionMode::Unavailable
        },
    })
}

fn project_tool_images(messages: &mut [Message], support: ImageInputSupport, text_limit: usize) {
    let mut notice_sent = false;
    for message in messages {
        let Message::ToolResult {
            content,
            status,
            memory: Some(memory),
            ..
        } = message
        else {
            continue;
        };
        if !memory.has_images()
            || (*status != trogonai_harness_types::ToolStatus::Denied && support == ImageInputSupport::Native)
        {
            continue;
        }
        *memory = memory.clone().carrying(Vec::new());
        if *status == trogonai_harness_types::ToolStatus::Denied || notice_sent {
            continue;
        }
        let notice = match support {
            ImageInputSupport::NonNative => {
                "[Tool images were not sent: this model does not accept images. These tool images have no authorized Vision catalog IDs. Use a model with native image support or provide permitted prompt attachments.]\n"
            }
            ImageInputSupport::Unknown => {
                "[Tool images were not sent: native image support is unconfirmed. These tool images have no authorized Vision catalog IDs. Use a model with confirmed native image support or provide permitted prompt attachments.]\n"
            }
            ImageInputSupport::Native => unreachable!(),
        };
        let notice = trogonai_harness_text::prefix_by_bytes(notice, text_limit);
        let retained = trogonai_harness_text::prefix_by_bytes(content, text_limit.saturating_sub(notice.len()));
        let truncated = retained.len() < content.len();
        *content = format!("{notice}{retained}");
        if truncated {
            *memory = memory.clone().marking_truncated();
        }
        notice_sent = true;
    }
}

/// Builds the view for the route that hands the provider no image bytes.
///
/// Every message loses its attachments, and the current prompt gains the
/// reference list. An empty catalog gains nothing: there is no list to show,
/// and the prompt is left exactly as written.
///
/// # Errors
///
/// Returns [`ProjectTextOnlyError`] when the catalog cannot be projected, or
/// when `current_user_message_index` does not name a user prompt.
pub fn project_text_only_messages(
    messages: &[Message],
    current_user_message_index: usize,
    catalog: &[ImageAttachment],
) -> Result<Vec<Message>, ProjectTextOnlyError> {
    let mut projected = messages.to_vec();
    for message in &mut projected {
        if let Message::User { images, .. } = message {
            images.clear();
        }
    }
    if catalog.is_empty() {
        return Ok(projected);
    }

    let Some(Message::User { content, .. }) = projected.get_mut(current_user_message_index) else {
        return Err(ProjectTextOnlyError::MissingUserMessage);
    };
    let references = project_image_references(catalog)?;
    if content.is_empty() {
        *content = references;
    } else {
        write!(content, "\n\n{references}").expect(WRITE_CANNOT_FAIL);
    }
    Ok(projected)
}

/// Builds the view for the route that hands the provider the image bytes.
///
/// Vision calls and their results are dropped from that view, because on this
/// route the provider is looking at the images itself and a transcript of it
/// asking a tool to look would only confuse the matter. The exception is the
/// current turn's own rejections: a Vision call this turn made that came back
/// saying the native route was unavailable is kept, along with the call it
/// answers, so the model can see why it was told no rather than watching its
/// own call vanish.
#[must_use]
pub fn project_native_messages(messages: &[Message], current_user_message_index: usize) -> Vec<Message> {
    if !mentions_vision(messages) {
        return messages.to_vec();
    }

    let mut projected: Vec<Message> = Vec::with_capacity(messages.len());
    for (message_index, message) in messages.iter().enumerate() {
        if is_vision_result(message)
            && !(message_index >= current_user_message_index
                && is_paired_native_route_rejection_result(messages, message_index))
        {
            continue;
        }

        let Message::Assistant {
            content, tool_calls, ..
        } = message
        else {
            projected.push(message.clone());
            continue;
        };

        let retained: Vec<_> = tool_calls
            .iter()
            .enumerate()
            .filter(|&(call_index, call)| {
                call.name.as_str() != VISION_TOOL_NAME
                    || (message_index >= current_user_message_index
                        && native_route_rejection_result_index(messages, message_index, call_index).is_some())
            })
            .map(|(_, call)| call.clone())
            .collect();

        if retained.len() == tool_calls.len() {
            projected.push(message.clone());
            continue;
        }
        if retained.is_empty() && content.as_ref().is_none_or(String::is_empty) {
            continue;
        }
        projected.push(Message::assistant(content.clone(), retained));
    }
    projected
}

fn mentions_vision(messages: &[Message]) -> bool {
    messages.iter().any(|message| match message {
        Message::ToolResult { tool_name, .. } => tool_name.as_str() == VISION_TOOL_NAME,
        Message::Assistant { tool_calls, .. } => tool_calls.iter().any(|call| call.name.as_str() == VISION_TOOL_NAME),
        _ => false,
    })
}

fn is_vision_result(message: &Message) -> bool {
    matches!(message, Message::ToolResult { tool_name, .. } if tool_name.as_str() == VISION_TOOL_NAME)
}

fn is_native_route_rejection(message: &Message) -> bool {
    let Message::ToolResult { content, .. } = message else {
        return false;
    };
    is_execution_failure(content) && content.contains(NATIVE_ROUTE_UNAVAILABLE_MESSAGE)
}

fn native_route_rejection_result_index(
    messages: &[Message],
    assistant_message_index: usize,
    call_index: usize,
) -> Option<usize> {
    let Some(Message::Assistant { tool_calls, .. }) = messages.get(assistant_message_index) else {
        return None;
    };
    let call = tool_calls.get(call_index)?;
    if call.name.as_str() != VISION_TOOL_NAME {
        return None;
    }

    messages
        .iter()
        .enumerate()
        .skip(assistant_message_index + 1)
        .take_while(|(_, message)| matches!(message, Message::ToolResult { .. }))
        .find(|(_, message)| {
            let Message::ToolResult {
                tool_name,
                tool_call_id,
                ..
            } = message
            else {
                return false;
            };
            tool_name.as_str() == VISION_TOOL_NAME && *tool_call_id == call.id && is_native_route_rejection(message)
        })
        .map(|(index, _)| index)
}

fn is_paired_native_route_rejection_result(messages: &[Message], result_index: usize) -> bool {
    if !matches!(messages.get(result_index), Some(Message::ToolResult { .. })) {
        return false;
    }

    let mut block_start = result_index;
    while block_start > 0 && matches!(messages[block_start - 1], Message::ToolResult { .. }) {
        block_start -= 1;
    }
    if block_start == 0 {
        return false;
    }
    let assistant_message_index = block_start - 1;
    let Some(Message::Assistant { tool_calls, .. }) = messages.get(assistant_message_index) else {
        return false;
    };

    (0..tool_calls.len()).any(|call_index| {
        native_route_rejection_result_index(messages, assistant_message_index, call_index) == Some(result_index)
    })
}

#[cfg(test)]
mod tests;
