use std::collections::VecDeque;

use serde_json::Value;
use trogon_sandbox_contract::TerminalOutput;

use crate::constants::{MAX_BYTES, MAX_FRAMES};

/// A single ordered window covers both replay and live delivery. Slow sockets never stall the worker.
#[derive(Default)]
pub(crate) struct TerminalHistory {
    frames: VecDeque<(u64, Value)>,
    bytes: usize,
    next: u64,
    ended: bool,
    reset: Option<u64>,
}

impl TerminalHistory {
    pub(crate) fn recovered(seen: Option<u64>) -> Self {
        Self {
            next: seen.map_or(0, |seq| seq.saturating_add(1)),
            ..Self::default()
        }
    }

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
        if frame["type"] == "resync" {
            if let Some(from) = frame["from_seq"].as_u64().filter(|from| *from >= self.next) {
                self.reset = Some(from);
                self.next = from;
            }
            return;
        }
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

    pub(crate) fn read(&self, cursor: &mut u64, reset_seen: &mut Option<u64>) -> Vec<Value> {
        let mut batch = Vec::new();
        if let Some(from) = self.reset.filter(|from| *from >= *cursor && *reset_seen != Some(*from)) {
            let Ok(reset) = serde_json::to_value(TerminalOutput::Resync { from_seq: from }) else {
                return batch;
            };
            *reset_seen = Some(from);
            batch.push(reset);
            *cursor = from;
        }
        for (seq, frame) in &self.frames {
            if *seq < *cursor {
                continue;
            }
            if *seq > *cursor {
                let Ok(reset) = serde_json::to_value(TerminalOutput::Resync { from_seq: *seq }) else {
                    break;
                };
                batch.push(reset);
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
mod tests;
