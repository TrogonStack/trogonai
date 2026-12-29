//! Reading a gateway error body.

use std::fmt::Write as _;

use serde_json::{Map, Value};
use trogonai_harness_text::{TerminalSafe, mask_secrets};

use trogonai_harness_types::HttpStatus;

mod constants;
use constants::{MAX_PUBLISHED_ERROR_BYTES, MAX_RECOVERY_DIAGNOSTIC_BYTES};

/// What a person is told when a request failed.
///
/// The headline separates a refusal from a failure, because the two ask for
/// different things from whoever reads them.
#[must_use]
pub fn error_message(status: HttpStatus, detail: &str) -> String {
    let title = if status.denies_access() {
        "API access denied"
    } else {
        "API request failed"
    };
    http_diagnostic(status, detail, Some(title), MAX_PUBLISHED_ERROR_BYTES)
}

/// Keeps a `413` readable as one once it travels as a bad request.
pub(crate) fn oversized_request_detail(detail: String) -> String {
    let rendered = detail
        .strip_prefix("API request failed · ")
        .unwrap_or(&detail)
        .strip_prefix("HTTP 413")
        .is_some_and(|after| after.is_empty() || after.starts_with(": ") || after.starts_with(" · "));
    if rendered || crate::stream_failure::names_oversized_request(&detail) {
        detail
    } else {
        error_message(HttpStatus::new(413), &detail)
    }
}

/// What a retry policy is told when a request failed.
///
/// The same body without the headline: a policy reads the status, the provider
/// and the code, and a sentence framing them is only length.
#[must_use]
pub fn recovery_diagnostic(status: HttpStatus, detail: &str) -> String {
    http_diagnostic(status, detail, None, MAX_RECOVERY_DIAGNOSTIC_BYTES)
}

fn http_diagnostic(status: HttpStatus, detail: &str, title: Option<&str>, max_bytes: usize) -> String {
    if detail.is_empty() {
        return format!("HTTP {status}");
    }

    let Ok(Value::Object(root)) = serde_json::from_str(detail) else {
        return fallback_bounded(status, detail, max_bytes);
    };
    let recovery_code = crate::stream_failure::recovery_code(&root);
    let Some(error) = root
        .get("error")
        .and_then(Value::as_object)
        .or_else(|| recovery_code.map(|_| root.get("providerError").and_then(Value::as_object).unwrap_or(&root)))
    else {
        return fallback_bounded(status, detail, max_bytes);
    };

    let param = error.get("param").and_then(Value::as_object);
    let code = string_field(error, "code")
        .or_else(|| string_field(error, "type"))
        .or_else(|| param.and_then(|param| string_field(param, "name")));
    let message = string_field(error, "message").or_else(|| param.and_then(|param| string_field(param, "message")));
    let provider = string_field(error, "provider").or_else(|| message.and_then(provider_from_gateway_message));

    let mut raw = String::new();
    if let Some(title) = title {
        let _ = write!(raw, "{title} · ");
    }
    let _ = write!(raw, "HTTP {status}");
    if let Some(name) = recovery_code {
        let _ = write!(raw, " [{name}]");
    }
    let code = code.filter(|&name| Some(name) != recovery_code);
    let message = message.filter(|&text| Some(text) != recovery_code);
    if let Some(provider) = provider {
        let _ = write!(raw, " · Provider: {provider}");
    }
    match (code, message) {
        (Some(code), Some(message)) if code != message => {
            let _ = write!(raw, " · {code}: {message}");
        }
        (Some(code), _) => {
            let _ = write!(raw, " · {code}");
        }
        (None, Some(message)) => {
            let _ = write!(raw, " · {message}");
        }
        (None, None) => {}
    }
    sanitize_external_text(&raw, max_bytes)
}

fn fallback_bounded(status: HttpStatus, detail: &str, max_bytes: usize) -> String {
    sanitize_external_text(&format!("HTTP {status}: {detail}"), max_bytes)
}

/// Masks credentials, then bounds and escapes what is left.
///
/// Both steps, in this order, every time text from the body reaches a caller.
/// A body is written by whoever answered the request, so it is neither trusted
/// to omit a key that was echoed back nor trusted to be printable.
fn sanitize_external_text(raw: &str, max_bytes: usize) -> String {
    let masked = mask_secrets(raw);
    TerminalSafe::encode(masked.as_str().as_bytes(), max_bytes).into_string()
}

/// Which field a request was rejected over, when the body says.
///
/// Answers `None` for a body that failed for any other reason, including one
/// that names a provider or a plan rather than a field: a caller asking this
/// wants to know what to change in the request.
#[must_use]
pub fn schema_diagnostic(detail: &str) -> Option<String> {
    if detail.is_empty() {
        return None;
    }
    let error = error_object(detail)?;
    let message = string_field(&error, "message");

    let path = error.get("param").and_then(param_path);
    let expected = string_field(&error, "expected").or_else(|| schema_kind_after(message, "expected "));
    let received = string_field(&error, "received").or_else(|| schema_kind_after(message, "received "));

    if path.is_none() && expected.is_none() && received.is_none() {
        return None;
    }

    let mut out = String::new();
    for (label, value) in [
        ("path=", path.as_deref()),
        ("expected=", expected),
        ("received=", received),
    ] {
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            continue;
        };
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(label);
        push_safe_token(&mut out, value);
    }
    if out.is_empty() { None } else { Some(out) }
}

fn error_object(detail: &str) -> Option<Map<String, Value>> {
    let root: Value = serde_json::from_str(detail).ok()?;
    let error = root.as_object()?.get("error")?;
    error.as_object().cloned()
}

fn string_field<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str()
}

/// The field path a schema error points at, as a dotted token.
///
/// The gateway spells this three ways: a bare string, an array of segments, and
/// an array of issue objects that each carry their own path. All three answer
/// the same question, so all three are read.
fn param_path(value: &Value) -> Option<String> {
    let mut out = String::new();
    write_param_path(&mut out, value).then_some(out)
}

fn write_param_path(out: &mut String, value: &Value) -> bool {
    match value {
        Value::String(text) => {
            if text.is_empty() {
                return false;
            }
            push_safe_token(out, text);
            true
        }
        Value::Array(items) => {
            if items.is_empty() {
                return false;
            }
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push('.');
                }
                match item {
                    Value::String(text) => push_safe_token(out, text),
                    Value::Number(number) if !number.is_f64() => {
                        let _ = write!(out, "{number}");
                    }
                    Value::Object(object) => {
                        let nested = object.get("path").or_else(|| object.get("param"));
                        match nested {
                            Some(nested) if write_param_path(out, nested) => {}
                            _ => out.push_str("object"),
                        }
                    }
                    other => out.push_str(json_kind_name(other)),
                }
            }
            true
        }
        Value::Object(object) => {
            if let Some(path) = object.get("path") {
                return write_param_path(out, path);
            }
            if let Some(param) = object.get("param") {
                return write_param_path(out, param);
            }
            false
        }
        _ => false,
    }
}

/// The word a message names after `expected ` or `received `.
///
/// The structured fields are preferred; this reads the sentence when the body
/// only wrote one.
fn schema_kind_after<'a>(message: Option<&'a str>, marker: &str) -> Option<&'a str> {
    let text = message?;
    let after = &text[text.find(marker)? + marker.len()..];
    let start = after
        .find(|scalar: char| !matches!(scalar, ' ' | '\'' | '"' | '`'))
        .unwrap_or(after.len());
    let kind = &after[start..];
    let end = kind
        .find(|scalar: char| !scalar.is_ascii_alphanumeric() && !matches!(scalar, '_' | '-'))
        .unwrap_or(kind.len());
    if end == 0 { None } else { Some(&kind[..end]) }
}

/// Appends text that has to survive being read as one token.
///
/// Anything outside the token alphabet collapses to a single underscore, so a
/// field name carrying a space, a quote, or a control byte cannot break the
/// `key=value` shape it is being written into. Text that survives none of that
/// becomes `unknown` rather than nothing, because an empty value reads as a key
/// with no answer.
fn push_safe_token(out: &mut String, raw: &str) {
    let mut wrote = false;
    let mut last_was_underscore = false;
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'[' | b']') {
            out.push(char::from(byte));
            wrote = true;
            last_was_underscore = byte == b'_';
        } else if !last_was_underscore {
            out.push('_');
            wrote = true;
            last_was_underscore = true;
        }
    }
    if !wrote {
        out.push_str("unknown");
    }
}

fn json_kind_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// The provider named in the sentence, when no field named it.
///
/// The gateway reports a routing refusal as prose ending in
/// `Providers considered: <name>.`, and a retry policy that cannot name the
/// provider cannot avoid it next time.
fn provider_from_gateway_message(message: &str) -> Option<&str> {
    const MARKER: &str = "Providers considered: ";
    let start = message.find(MARKER)? + MARKER.len();
    let text = trogonai_harness_text::width::trim_break_whitespace(&message[start..]);
    let end = text.find(['.', '\n', '\r', '\t']).unwrap_or(text.len());
    if end == 0 { None } else { Some(&text[..end]) }
}

#[cfg(test)]
mod tests;
