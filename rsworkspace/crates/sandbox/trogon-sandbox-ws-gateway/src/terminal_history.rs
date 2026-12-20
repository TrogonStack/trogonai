use std::collections::VecDeque;

use serde_json::{Value, json};

const MAX_FRAMES: usize = 64;
const MAX_BYTES: usize = 8192;

/// A single ordered window covers both replay and live delivery. Slow sockets never stall the worker.
#[derive(Default)]
pub(crate) struct TerminalHistory {
    frames: VecDeque<(u64, Value)>,
    bytes: usize,
    next: u64,
    ended: bool,
}

impl TerminalHistory {
    pub(crate) fn ended(&self) -> bool {
        self.ended
    }

    pub(crate) fn next(&self) -> u64 {
        self.next
    }

    pub(crate) fn start(&self, seen: Option<u64>) -> u64 {
        if seen.is_none() {
            return self.frames.front().map_or(self.next, |(seq, _)| *seq);
        }
        seen.map_or(0, |seq| seq.saturating_add(1))
    }

    pub(crate) fn push(&mut self, frame: Value) {
        let Some(seq) = frame["seq"].as_u64() else { return };
        if seq < self.next || self.ended {
            return;
        }
        self.next = seq.saturating_add(1);
        self.ended = frame["type"] == "exit";
        self.bytes += size(&frame);
        self.frames.push_back((seq, frame));
        while self.frames.len() > MAX_FRAMES || (self.frames.len() > 1 && self.bytes > MAX_BYTES) {
            if let Some((_, old)) = self.frames.pop_front() {
                self.bytes -= size(&old);
            }
        }
    }

    pub(crate) fn read(&self, cursor: &mut u64) -> Vec<Value> {
        let mut batch = Vec::new();
        for (seq, frame) in &self.frames {
            if *seq < *cursor {
                continue;
            }
            if *seq > *cursor {
                batch.push(json!({"type":"resync", "from_seq":seq}));
            }
            batch.push(frame.clone());
            *cursor = seq.saturating_add(1);
        }
        batch
    }
}

fn size(frame: &Value) -> usize {
    frame["data"].as_str().map_or(0, str::len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_holes_without_replaying_seen_frames() {
        let mut history = TerminalHistory::default();
        for seq in [0, 1, 1, 4] {
            history.push(json!({"type":"data", "seq":seq, "data":"eA=="}));
        }
        let mut cursor = 2;
        assert_eq!(
            history.read(&mut cursor),
            vec![
                json!({"type":"resync","from_seq":4}),
                json!({"type":"data","seq":4,"data":"eA=="})
            ]
        );
        assert!(history.read(&mut cursor).is_empty());
    }

    #[test]
    fn keeps_the_latest_chunk_even_when_larger_than_the_window() {
        let mut history = TerminalHistory::default();
        history.push(json!({"type":"data","seq":0,"data":"eA=="}));
        history.push(json!({"type":"data","seq":1,"data":"x".repeat(MAX_BYTES+1)}));
        let batch = history.read(&mut 0);
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0], json!({"type":"resync","from_seq":1}));
    }
}
