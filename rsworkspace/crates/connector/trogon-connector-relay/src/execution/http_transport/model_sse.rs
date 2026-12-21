use super::{
    HttpAdmissionRequest, ProviderReply, ProviderResponseObservation, ResponseMode, StreamSender, TransportError,
    classify_response_error, contains_secret, native_responses,
};

#[derive(serde::Deserialize)]
struct StreamRequest {
    stream: bool,
}

#[derive(serde::Deserialize)]
struct MessagesRequest {
    model: String,
    messages: Vec<serde::de::IgnoredAny>,
    #[serde(default, deserialize_with = "stream_flag")]
    stream: Option<bool>,
}

// Missing means a finite response. An explicit null is ambiguous.
fn stream_flag<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<bool>, D::Error> {
    <bool as serde::Deserialize>::deserialize(input).map(Some)
}

fn valid_beta(value: &str) -> bool {
    value.len() <= super::constants::MAX_ANTHROPIC_BETA_BYTES
        && value.split(',').all(|part| {
            let name = part.trim_matches(' ');
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}

fn messages_streaming(path_query: &str, body: &[u8]) -> Result<bool, TransportError> {
    let path = path_query.strip_suffix("?beta=true").unwrap_or(path_query);
    if !matches!(path, "/v1/messages" | "/v1/messages/count_tokens") {
        return Err(TransportError::RestrictionDenied);
    }
    let json = std::str::from_utf8(body).map_err(|_| TransportError::RestrictionDenied)?;
    let request: MessagesRequest = serde_json::from_str(json).map_err(|_| TransportError::RestrictionDenied)?;
    if request.model.trim().is_empty()
        || request.messages.is_empty()
        || (path == "/v1/messages/count_tokens" && request.stream.is_some())
    {
        return Err(TransportError::RestrictionDenied);
    }
    Ok(request.stream.unwrap_or(false))
}

pub(super) fn validate_request(
    request: &HttpAdmissionRequest<'_>,
    path_query: &str,
    headers: &[(String, String)],
) -> Result<Option<StreamSender>, TransportError> {
    let has = |name: &str, value: &str| {
        headers
            .iter()
            .any(|(key, field)| key.eq_ignore_ascii_case(name) && field.trim_ascii().eq_ignore_ascii_case(value))
    };
    if matches!(path_query, "/v1/models" | "/api/v1/key") {
        if request.method() != "GET"
            || !request.body().is_empty()
            || request.stream_sender().is_some()
            || !has("accept", "application/json")
            || !has("content-type", "application/json")
            || headers.iter().any(|(key, _)| {
                !["accept", "accept-encoding", "content-type"]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
            })
        {
            return Err(TransportError::RestrictionDenied);
        }
        return Ok(None);
    }
    if request.method() != "POST"
        || !has("content-type", "application/json")
        || request.body().trim_ascii_start().first() != Some(&b'{')
    {
        return Err(TransportError::RestrictionDenied);
    }
    if path_query == "/v1/responses" {
        if headers.iter().any(|(key, _)| {
            !["accept", "accept-encoding", "content-type"]
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name))
        }) {
            return Err(TransportError::RestrictionDenied);
        }
        if !serde_json::from_slice::<StreamRequest>(request.body()).is_ok_and(|body| body.stream) {
            return Err(TransportError::RestrictionDenied);
        }
    } else {
        if !has("anthropic-version", "2023-06-01")
            || headers
                .iter()
                .any(|(key, field)| key.eq_ignore_ascii_case("anthropic-beta") && !valid_beta(field))
        {
            return Err(TransportError::RestrictionDenied);
        }
        if !messages_streaming(path_query, request.body())? {
            if request.stream_sender().is_some() || !has("accept", "application/json") {
                return Err(TransportError::RestrictionDenied);
            }
            return Ok(None);
        }
    }
    if !has("accept", "text/event-stream") {
        return Err(TransportError::RestrictionDenied);
    }
    request
        .stream_sender()
        .filter(|sender| !sender.chunks.is_closed())
        .cloned()
        .map(Some)
        .ok_or(TransportError::InvalidBinding)
}

pub(super) fn content_type(content_types: &[&[u8]]) -> bool {
    let [value] = content_types else { return false };
    let mut fields = value.split(|byte| *byte == b';');
    fields
        .next()
        .is_some_and(|kind| kind.trim_ascii().eq_ignore_ascii_case(b"text/event-stream"))
        && fields
            .next()
            .is_none_or(|param| param.trim_ascii().eq_ignore_ascii_case(b"charset=utf-8"))
        && fields.next().is_none()
}

async fn emit(sender: &StreamSender, bytes: Vec<u8>, secrets: &[&[u8]]) -> Result<(), TransportError> {
    if contains_secret(&bytes, secrets) {
        return Err(TransportError::CredentialEcho);
    }
    sender
        .chunks
        .send(bytes)
        .await
        .map_err(|_| TransportError::ResponseIncomplete)
}

pub(super) async fn forward(
    mut response: reqwest::Response,
    sender: &StreamSender,
    secrets: &[&[u8]],
    limit: usize,
    observation: &mut ProviderResponseObservation,
    mut fallback: Option<native_responses::ContentType>,
) -> Result<ProviderReply, TransportError> {
    // A reviewed bearer literal cannot contain a line ending. Holding the
    // incomplete line prevents even a split echo from reaching the listener.
    if !matches!(secrets, [token] if !token.is_empty() && !token.contains(&b'\n') && !token.contains(&b'\r')) {
        return Err(TransportError::ResponseUnsupported);
    }
    let mut pending = Vec::new();
    let mut probe = native_responses::StreamProbe::default();
    let mut total = 0;
    while let Some(chunk) = response.chunk().await.map_err(classify_response_error)? {
        if chunk.len() > limit - total {
            observation.response_bytes = limit as u64;
            return Err(TransportError::ResponseContentTooLarge);
        }
        total += chunk.len();
        observation.response_bytes = total as u64;
        if let Some(end) = chunk.iter().rposition(|byte| matches!(byte, b'\r' | b'\n')) {
            let previous = pending.len();
            pending.extend_from_slice(&chunk[..=end]);
            if fallback.is_some() && probe.recognizes(&pending, previous) {
                fallback = None;
            }
            if fallback.is_none() {
                emit(sender, std::mem::take(&mut pending), secrets).await?;
            }
            pending.extend_from_slice(&chunk[end + 1..]);
        } else {
            pending.extend_from_slice(&chunk);
        }
        if fallback.is_some() && probe.exhausted(pending.len()) && *sender.mode.borrow() == ResponseMode::ModelStream {
            sender.mode.send_replace(ResponseMode::Buffered);
        }
    }
    if let Some(content_type) = fallback {
        return content_type.reply(200, pending, secrets);
    }
    if total == 0 {
        return Err(TransportError::ResponseIncomplete);
    }
    if !pending.is_empty() {
        emit(sender, pending, secrets).await?;
    }
    Ok(ProviderReply::Streamed(total as u64))
}
