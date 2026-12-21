//! A finite fallback must pass the complete credential check before any bytes leave the relay.
use super::{CheckedReply, ProviderReply, ProviderResponse, TransportError, contains_secret};

/// Canonical finite media types emitted by the native Responses relay.
#[must_use]
pub fn is_native_responses_content_type(value: &str) -> bool {
    if matches!(value, "application/json" | "text/plain" | "application/octet-stream") {
        return true;
    }
    let Some(subtype) = value.strip_prefix("application/") else {
        return false;
    };
    subtype.len() <= 127
        && subtype.ends_with("+json")
        && subtype.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && subtype
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"!#$&-^_.+".contains(&byte))
}

pub(super) struct ContentType(String);

pub(super) fn check(status: u16, types: &[&[u8]]) -> Result<CheckedReply, TransportError> {
    if !matches!(status, 200 | 400..=599) {
        return Err(TransportError::ResponseUnsupported);
    }
    let value = match types {
        [] => "application/octet-stream",
        [value] => std::str::from_utf8(value).map_err(|_| TransportError::ResponseUnsupported)?,
        _ => return Err(TransportError::ResponseUnsupported),
    };
    let mut fields = value.split(';');
    let kind = fields.next().unwrap_or_default().trim_ascii().to_ascii_lowercase();
    if let Some(charset) = fields.next()
        && (!charset.trim_ascii().eq_ignore_ascii_case("charset=utf-8")
            && !charset.trim_ascii().eq_ignore_ascii_case("charset=\"utf-8\"")
            || fields.next().is_some())
    {
        return Err(TransportError::ResponseUnsupported);
    }
    if status == 200 && kind == "text/event-stream" {
        return Ok(CheckedReply::Stream);
    }
    if !is_native_responses_content_type(&kind) {
        return Err(TransportError::ResponseUnsupported);
    }
    Ok(CheckedReply::Native(ContentType(kind)))
}

impl ContentType {
    pub(super) fn is_generic(&self) -> bool {
        matches!(self.0.as_str(), "application/octet-stream" | "text/plain")
    }

    pub(super) fn reply(self, status: u16, body: Vec<u8>, secrets: &[&[u8]]) -> Result<ProviderReply, TransportError> {
        if contains_secret(&body, secrets) || contains_secret(self.0.as_bytes(), secrets) {
            return Err(TransportError::CredentialEcho);
        }
        Ok(ProviderReply::Buffered(ProviderResponse {
            status,
            headers: vec![
                ("content-type".into(), self.0.into_bytes()),
                ("cache-control".into(), b"no-store".to_vec()),
                ("trogon-connection-response".into(), b"upstream".to_vec()),
            ],
            body,
        }))
    }
}

// Some upstreams send Responses events without declaring an SSE media type.
// Inspect only the first complete non-comment frame, never rewrite its bytes.
#[derive(Default)]
pub(super) struct StreamProbe {
    frame_start: usize,
    finite: bool,
}

impl StreamProbe {
    const MAX_PREFIX: usize = 64 * 1024;

    pub(super) fn exhausted(&self, bytes: usize) -> bool {
        self.finite || bytes >= Self::MAX_PREFIX
    }

    pub(super) fn recognizes(&mut self, pending: &[u8], previous: usize) -> bool {
        if self.finite {
            return false;
        }
        for i in previous..pending.len().min(Self::MAX_PREFIX) {
            if pending[i] != b'\n' {
                continue;
            }
            let frame = &pending[self.frame_start..=i];
            if !matches!(frame, b"\n" | b"\r\n") && !frame.ends_with(b"\n\n") && !frame.ends_with(b"\n\r\n") {
                continue;
            }
            self.frame_start = i + 1;
            let Ok(frame) = std::str::from_utf8(frame) else {
                self.finite = true;
                return false;
            };
            let frame = frame.strip_prefix('\u{feff}').unwrap_or(frame);
            if frame.lines().all(|line| line.is_empty() || line.starts_with(':')) {
                continue;
            }
            self.finite = true;
            return is_response_event(frame);
        }
        self.finite = pending.len() >= Self::MAX_PREFIX;
        false
    }
}

fn is_response_event(frame: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Event<'a> {
        r#type: &'a str,
    }

    let mut name = None;
    let mut data = None;
    for line in frame.lines().filter(|line| !line.is_empty() && !line.starts_with(':')) {
        match line.split_once(':') {
            Some(("event", value)) if name.is_none() => name = Some(value.trim_ascii_start()),
            Some(("data", value)) if data.is_none() => data = Some(value),
            Some(("id" | "retry", _)) => {}
            _ => return false,
        }
    }
    // Serde also accepts positional arrays for structs.
    let Some(event) = data
        .filter(|json| json.trim_ascii_start().starts_with('{'))
        .and_then(|json| serde_json::from_str::<Event<'_>>(json).ok())
    else {
        return false;
    };
    let kind = event.r#type;
    name.is_none_or(|name| name == kind)
        && (kind == "error" || kind.strip_prefix("response.").is_some_and(|suffix| !suffix.is_empty()))
}
