//! Typed shapes for the JSON objects several routes write.
//!
//! Each shape derives `Serialize` with its fields in the order the wire shows them, so a route
//! that used to spell an object out as a macro literal now names its fields and the compiler holds
//! the key set.

use serde::Serialize;
use serde_json::Value;

/// One typed shape as a JSON value.
///
/// The shapes here hold strings, numbers, booleans and JSON values only, so serializing one
/// cannot fail.
#[expect(
    clippy::expect_used,
    reason = "every caller passes a derived wire shape of strings, numbers, booleans and JSON values under string keys"
)]
pub(crate) fn to_value<T: Serialize + ?Sized>(shape: &T) -> Value {
    serde_json::to_value(shape).expect("a wire shape serializes")
}

/// `{"type": kind, "text": text}`, which several routes write for their text parts.
#[derive(Serialize)]
pub(crate) struct TextPart<'a> {
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) text: &'a str,
}

/// `{"type": "tool_use", "id": id}`, the reference a saved Anthropic turn keeps in place of a call.
#[derive(Serialize)]
pub(crate) struct ToolUseReference<'a> {
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) id: &'a str,
}

/// `{"effort": effort, "summary": "auto"}`, which both Responses routes ask reasoning with.
#[derive(Serialize)]
pub(crate) struct ReasoningRequest<'a> {
    pub(crate) effort: &'a str,
    pub(crate) summary: &'static str,
}
