use serde_json::{Value, json};
use trogon_sandbox_client::LogFollowEvent;

/// The JSON frame the mock streams for one log follow event.
pub(super) fn log_event(event: &LogFollowEvent) -> Value {
    match event {
        LogFollowEvent::Chunk(chunk) => json!({
            "type": "chunk",
            "log_seq": chunk.log_seq,
            "stream": chunk.stream,
            "seq": chunk.seq,
            "data": chunk.data,
        }),
        LogFollowEvent::End { next_seq, truncated } => {
            json!({"type": "end", "next_seq": next_seq, "truncated": truncated})
        }
        _ => json!({"type": "other"}),
    }
}
