//! AI Gateway stream properties: the turn that comes out is the turn that was
//! sent, however the provider cuts it into events and the socket cuts it into
//! reads.

use trogonai_harness_contracts::provider::StreamEvent;
use trogonai_harness_gateway::stream::StreamDecoder;

use crate::provider_turn::{Turn, assert_turn_matches};

pub type Input = Turn;

fn decode(body: &[u8], read_size: usize) -> Vec<StreamEvent> {
    let mut decoder = StreamDecoder::new();
    let mut events = Vec::new();
    for read in body.chunks(read_size) {
        events.extend(decoder.push(read).expect("a well-formed stream"));
    }
    events.extend(decoder.end().expect("a well-formed stream"));
    events
}

/// The completion, the streamed deltas, and the tool call match what was
/// generated exactly, and reading in pieces gives the events reading whole does.
pub fn turn_survives_event_and_read_splits(turn: &Turn) {
    let wire = turn.gateway();
    let body = turn.with_heartbeats(&wire.events);
    let split = decode(body.as_bytes(), turn.read_size());
    assert_turn_matches(&split, &wire.expected);
    assert_eq!(split, decode(body.as_bytes(), body.len().max(1)));
}

pub fn check(input: &Input) {
    turn_survives_event_and_read_splits(input);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("gateway_stream", check);
    }
}
