use super::{
    HttpAdmissionRequest, ProviderReply, ProviderResponseObservation, Sender, TransportError, classify_response_error,
    contains_secret,
};

#[derive(serde::Deserialize)]
struct StreamRequest {
    stream: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CountRequest {
    model: String,
    messages: [CountMessage; 1],
}

// Unlike an ordinary Serde struct, an untagged struct variant rejects a
// positional array in place of a message object.
#[derive(serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum CountMessage {
    Text { role: String, content: String },
}

fn valid_count(body: &[u8]) -> bool {
    let Ok(CountRequest {
        model,
        messages: [CountMessage::Text { role, content }],
    }) = serde_json::from_slice(body)
    else {
        return false;
    };
    !model.trim().is_empty() && role == "user" && content.len() <= 3 * 1024 && !content.trim().is_empty()
}

pub(super) fn validate_request(
    request: &HttpAdmissionRequest<'_>,
    path_query: &str,
    headers: &[(String, String)],
) -> Result<Option<Sender<Vec<u8>>>, TransportError> {
    let has = |name: &str, value: &str| {
        headers
            .iter()
            .any(|(key, field)| key.eq_ignore_ascii_case(name) && field.trim_ascii().eq_ignore_ascii_case(value))
    };
    if request.method() != "POST"
        || !has("content-type", "application/json")
        || request.body().trim_ascii_start().first() != Some(&b'{')
    {
        return Err(TransportError::RestrictionDenied);
    }
    // Counting uses the same signed grant and bearer placement, but only the
    // finite response path. A count request never opens a stream.
    if path_query == "/v1/messages/count_tokens" {
        if request.stream_sender().is_some()
            || !has("accept", "application/json")
            || !has("anthropic-version", "2023-06-01")
            || !valid_count(request.body())
        {
            return Err(TransportError::RestrictionDenied);
        }
        return Ok(None);
    }
    if !matches!(path_query, "/v1/messages" | "/v1/responses")
        || !has("accept", "text/event-stream")
        || !serde_json::from_slice::<StreamRequest>(request.body()).is_ok_and(|body| body.stream)
    {
        return Err(TransportError::RestrictionDenied);
    }
    request
        .stream_sender()
        .filter(|sender| !sender.is_closed())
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

async fn emit(sender: &Sender<Vec<u8>>, bytes: Vec<u8>, secrets: &[&[u8]]) -> Result<(), TransportError> {
    if contains_secret(&bytes, secrets) {
        return Err(TransportError::CredentialEcho);
    }
    sender.send(bytes).await.map_err(|_| TransportError::ResponseIncomplete)
}

pub(super) async fn forward(
    mut response: reqwest::Response,
    sender: &Sender<Vec<u8>>,
    secrets: &[&[u8]],
    limit: usize,
    observation: &mut ProviderResponseObservation,
) -> Result<ProviderReply, TransportError> {
    // A reviewed bearer literal cannot contain a line ending. Holding the
    // incomplete line prevents even a split echo from reaching the listener.
    if !matches!(secrets, [token] if !token.is_empty() && !token.contains(&b'\n') && !token.contains(&b'\r')) {
        return Err(TransportError::ResponseUnsupported);
    }
    let mut pending = Vec::new();
    let mut total = 0;
    while let Some(chunk) = response.chunk().await.map_err(classify_response_error)? {
        if chunk.len() > limit - total {
            observation.response_bytes = limit as u64;
            return Err(TransportError::ResponseContentTooLarge);
        }
        total += chunk.len();
        observation.response_bytes = total as u64;
        if let Some(end) = chunk.iter().rposition(|byte| matches!(byte, b'\r' | b'\n')) {
            pending.extend_from_slice(&chunk[..=end]);
            emit(sender, std::mem::take(&mut pending), secrets).await?;
            pending.extend_from_slice(&chunk[end + 1..]);
        } else {
            pending.extend_from_slice(&chunk);
        }
    }
    if total == 0 {
        return Err(TransportError::ResponseIncomplete);
    }
    if !pending.is_empty() {
        emit(sender, pending, secrets).await?;
    }
    Ok(ProviderReply::Streamed(total as u64))
}
