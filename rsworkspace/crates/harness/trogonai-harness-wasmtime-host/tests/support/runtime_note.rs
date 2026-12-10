//! The runtime guidance note a step can append to what the model is shown.
//!
//! The runtime paces a turn by telling the model how many steps it has left,
//! in a `<context-note kind="runtime-guidance">` that follows the user's text
//! or a tool result in the same message. Tests that assert the text a provider
//! received read the body ahead of that note.

pub mod constants;

/// The body of `content` ahead of any runtime guidance note appended to it.
pub fn without_note(content: &str) -> &str {
    content
        .split_once(constants::NOTE_START)
        .map_or(content, |(body, _note)| body)
}
