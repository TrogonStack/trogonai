use trogon_sandbox_contract::{LifecycleEvent, OutputStream};

const MAX_TEXT_BYTES: usize = 8 * 1024;
const MAX_EVENTS_PER_STREAM: usize = 32;
const TRUNCATION_MARKER: &str = "[output truncated]\n";

pub(crate) fn output_events(stream: OutputStream, bytes: &[u8], truncated: bool) -> Vec<LifecycleEvent> {
    let text = String::from_utf8_lossy(bytes);
    let mut remaining = text.as_ref();
    let mut events = Vec::new();
    while !remaining.is_empty() {
        let end = remaining.floor_char_boundary(remaining.len().min(MAX_TEXT_BYTES));
        let last_slot = events.len() == MAX_EVENTS_PER_STREAM - 1;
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
            text: TRUNCATION_MARKER.to_owned(),
        });
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_short_lines_and_splits_long_utf8_output_with_a_bounded_event_count() {
        let short = "hi\n".repeat(1000);
        assert_eq!(output_events(OutputStream::Stdout, short.as_bytes(), false).len(), 1);
        let long = "界\0".repeat(MAX_EVENTS_PER_STREAM * MAX_TEXT_BYTES);
        let events = output_events(OutputStream::Stderr, long.as_bytes(), false);
        assert_eq!(events.len(), MAX_EVENTS_PER_STREAM);
        let mut actual = String::new();
        for event in &events[..events.len() - 1] {
            let LifecycleEvent::Output {
                stream: OutputStream::Stderr,
                text,
            } = event
            else {
                panic!("expected stderr output");
            };
            assert!(text.len() <= MAX_TEXT_BYTES);
            assert!(serde_json::to_vec(event).expect("serializes").len() < 64 * 1024);
            actual.push_str(text);
        }
        assert!(long.starts_with(&actual));
        assert!(matches!(events.last(), Some(LifecycleEvent::Output { text, .. }) if text == TRUNCATION_MARKER));
    }
}
