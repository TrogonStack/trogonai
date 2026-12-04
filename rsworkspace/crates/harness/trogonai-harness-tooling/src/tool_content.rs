//! Host tool results that carry images beside text.

use serde_json::Value;
use trogonai_harness_contracts::ToolOutcome;
use trogonai_harness_mcp::tool_image::{MAX_RESULT_FRAME_BYTES, extract as extract_tool_images};
use trogonai_harness_types::ToolName;

use crate::limits::OutputLimit;
use crate::model_output::ModelOutput;

mod constants;
use constants::HOST_TOOL;

/// Why a host image frame could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseRichResultError {
    /// The frame exceeded the bounded result size.
    #[error("Host image result exceeded its bounded frame limit")]
    FrameTooLarge,
    /// The frame was not valid JSON with the expected shape.
    #[error("Host tool returned invalid image content")]
    InvalidContent,
    /// The frame omitted required text.
    #[error("Host image result requires text")]
    MissingText,
    /// The frame omitted required images.
    #[error("Host image result requires images")]
    MissingImages,
    /// An image block could not be used.
    #[error("Host tool image could not be used: {0}")]
    InvalidImage(&'static str),
}

/// Reads a host image result frame into a rich tool outcome.
///
/// Unsupported image blocks are omitted and a notice is prepended to the text when any were
/// dropped.
///
/// # Errors
///
/// Returns [`ParseRichResultError`] when the frame is malformed or out of bounds.
pub fn parse_rich_result(
    bytes: &str,
    text_limit: OutputLimit,
    is_error: bool,
) -> Result<ToolOutcome, ParseRichResultError> {
    if bytes.len() > MAX_RESULT_FRAME_BYTES {
        return Err(ParseRichResultError::FrameTooLarge);
    }

    let parsed: Value = serde_json::from_str(bytes).map_err(|_| ParseRichResultError::InvalidContent)?;
    let object = parsed.as_object().ok_or(ParseRichResultError::InvalidContent)?;

    let text = object
        .get("text")
        .and_then(Value::as_str)
        .ok_or(ParseRichResultError::MissingText)?;
    let values = object
        .get("images")
        .and_then(Value::as_array)
        .ok_or(ParseRichResultError::MissingImages)?;

    if !values.iter().all(|item| item.is_object()) {
        return Err(ParseRichResultError::InvalidContent);
    }

    let images = extract_tool_images(values);
    let omitted = images.len() != values.len();
    let source = if omitted {
        format!("[Unsupported tool images were omitted.]\n{text}")
    } else {
        text.to_owned()
    };

    let tool = ToolName::new(HOST_TOOL).expect("host_tool is a valid tool name");
    let body = ModelOutput::prepare(&tool, &source, text_limit).into_string();
    let mut outcome = ToolOutcome::text(body).with_images(images);
    if is_error {
        outcome = outcome.as_error();
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests;
