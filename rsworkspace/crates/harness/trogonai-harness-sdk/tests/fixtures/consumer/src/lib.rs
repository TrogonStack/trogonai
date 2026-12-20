//! Application-shaped acceptance against the intended public Rust dependencies.

/// The prompt as it was typed, without the context note the agent appends to a user message.
pub fn typed_prompt(content: &str) -> &str {
    content
        .strip_suffix("</context-note>")
        .and_then(|noted| noted.split_once("\n\n<context-note "))
        .map_or(content, |(prompt, _)| prompt)
}
