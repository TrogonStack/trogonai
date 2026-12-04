//! Describing a request the runtime sent without repeating what was in it.

use std::fmt::Write as _;

use serde_json::Value;
use serde_json::error::Category;

mod constants;
pub use constants::MAX_PROMPT_SHAPE_ENTRIES;

/// A one-line account of a request's shape, safe to log.
#[must_use]
pub fn request_shape_summary(payload: &str) -> String {
    let mut out = format!("bytes={}", payload.len());

    let root: Value = match serde_json::from_str(payload) {
        Ok(root) => root,
        Err(error) => {
            let _ = write!(out, " parse_error={}", parse_error_kind(&error));
            return out;
        }
    };
    let Value::Object(root) = root else {
        let _ = write!(out, " root={}", kind_name(&root));
        return out;
    };

    summarize_prompt(&mut out, root.get("prompt"));

    if let Some(tools) = root.get("tools") {
        let _ = write!(out, " tools={}", kind_name(tools));
        if let Some(listed) = tools.as_array() {
            let _ = write!(out, " tools_count={}", listed.len());
        }
    }
    if let Some(tool_choice) = root.get("toolChoice") {
        summarize_tool_choice(&mut out, tool_choice);
    }
    if let Some(options) = root.get("providerOptions") {
        let _ = write!(out, " providerOptions={}", kind_name(options));
        if let Some(named) = options.as_object() {
            let _ = write!(out, " providerOptions_count={}", named.len());
        }
    }
    out
}

fn summarize_prompt(out: &mut String, prompt: Option<&Value>) {
    let Some(prompt) = prompt else {
        out.push_str(" prompt=missing");
        return;
    };
    let Some(entries) = prompt.as_array() else {
        let _ = write!(out, " prompt={}", kind_name(prompt));
        return;
    };

    let _ = write!(out, " prompt_count={}", entries.len());
    let described = entries.len().min(MAX_PROMPT_SHAPE_ENTRIES);
    for (index, entry) in entries[..described].iter().enumerate() {
        let _ = write!(out, " prompt.{index}");
        let Some(fields) = entry.as_object() else {
            let _ = write!(out, " entry={}", kind_name(entry));
            continue;
        };
        match fields.get("role") {
            Some(Value::String(role)) => {
                out.push_str(" role=");
                push_safe_token(out, role);
            }
            Some(other) => {
                let _ = write!(out, " role={}", kind_name(other));
            }
            None => out.push_str(" role=missing"),
        }
        match fields.get("content") {
            Some(content) => {
                let _ = write!(out, " content={}", kind_name(content));
                if let Some(parts) = content.as_array() {
                    let _ = write!(out, " parts={}", parts.len());
                }
            }
            None => out.push_str(" content=missing"),
        }
    }
    if entries.len() > described {
        let _ = write!(out, " prompt_omitted={}", entries.len() - described);
    }
}

fn summarize_tool_choice(out: &mut String, tool_choice: &Value) {
    let Some(fields) = tool_choice.as_object() else {
        let _ = write!(out, " toolChoice={}", kind_name(tool_choice));
        return;
    };
    match fields.get("type") {
        Some(Value::String(chosen)) => {
            out.push_str(" toolChoice=");
            push_safe_token(out, chosen);
        }
        Some(other) => {
            let _ = write!(out, " toolChoice={}", kind_name(other));
        }
        None => out.push_str(" toolChoice=object"),
    }
}

/// Keeps the characters a log line reads back unambiguously, and nothing else.
///
/// A run of anything else becomes a single underscore, so the length of what was
/// dropped says nothing about it either. A token that survives as nothing at all
/// is spelled `unknown` rather than left empty, because an empty value beside a
/// key reads as a value that was present and blank.
fn push_safe_token(out: &mut String, raw: &str) {
    let mut wrote_anything = false;
    let mut after_replacement = false;
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/' | b'[' | b']') {
            out.push(char::from(byte));
            wrote_anything = true;
            after_replacement = byte == b'_';
        } else if !after_replacement {
            out.push('_');
            wrote_anything = true;
            after_replacement = true;
        }
    }
    if !wrote_anything {
        out.push_str("unknown");
    }
}

fn kind_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(crate) fn parse_error_kind(error: &serde_json::Error) -> &'static str {
    match error.classify() {
        Category::Io => "io",
        Category::Syntax => "syntax",
        Category::Data => "data",
        Category::Eof => "eof",
    }
}

#[cfg(test)]
mod tests;
