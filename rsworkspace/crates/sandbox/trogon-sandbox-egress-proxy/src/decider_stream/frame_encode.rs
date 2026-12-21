use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct HelloOut {
    pub(super) t: &'static str,
    pub(super) proto: u64,
}

/// A message that could not be serialized into a frame.
#[derive(Debug, thiserror::Error)]
#[error("could not encode a decider frame: {0}")]
pub struct FrameEncodeError(#[from] serde_json::Error);

pub fn encode_frame(message: &impl Serialize) -> Result<Vec<u8>, FrameEncodeError> {
    let body = serde_json::to_vec(message)?;
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

pub(super) fn encode_body_frame(id: u64, data: &[u8], cut: bool) -> Vec<u8> {
    let encoded = STANDARD.encode(data);
    let tail = if cut { ",\"cut\":true}" } else { "}" };
    let body = format!("{{\"t\":\"body\",\"id\":{id},\"data\":\"{encoded}\"{tail}");
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(body.as_bytes());
    frame
}

#[cfg(test)]
mod tests;
