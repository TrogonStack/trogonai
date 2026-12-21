use trogon_sandbox_contract::{LifecycleEvent, OutputStream};

use crate::constants;

pub(crate) fn output_events(stream: OutputStream, bytes: &[u8], truncated: bool) -> Vec<LifecycleEvent> {
    let text = String::from_utf8_lossy(bytes);
    let mut remaining = text.as_ref();
    let mut events = Vec::new();
    while !remaining.is_empty() {
        let end = remaining.floor_char_boundary(remaining.len().min(constants::MAX_TEXT_BYTES));
        let last_slot = events.len() == constants::MAX_EVENTS_PER_STREAM - 1;
        if last_slot && (truncated || end < remaining.len()) {
            break;
        }
        let (chunk, rest) = remaining.split_at(end);
        events.push(LifecycleEvent::Output {
            stream,
            text: chunk.to_owned(),
        });
        remaining = rest;
    }
    if truncated || !remaining.is_empty() {
        events.push(LifecycleEvent::Output {
            stream,
            text: constants::TRUNCATION_MARKER.to_owned(),
        });
    }
    events
}

#[cfg(test)]
mod tests;
