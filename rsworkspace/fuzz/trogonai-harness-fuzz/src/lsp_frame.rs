//! Content-Length framing properties: any stream of bytes, delivered in any
//! chunks, either yields frames or stops with a reason, never more than the
//! limit at once; and messages written by the encoder come back exactly,
//! however the pipe split them.

use arbitrary::Arbitrary;
use futures_executor::block_on;
use trogonai_harness_host::ChildOutput;
use trogonai_harness_jsonrpc::{ContentLengthFraming, FrameReader, Framing};

#[derive(Arbitrary, Debug)]
pub enum Input {
    /// Messages to encode, and where to cut the wire.
    RoundTrip { bodies: Vec<String>, cuts: Vec<u16> },
    /// Arbitrary bytes, where to cut them, and a frame limit.
    Raw {
        bytes: Vec<u8>,
        cuts: Vec<u16>,
        max_frame_bytes: u16,
    },
}

fn chunked(wire: &[u8], cuts: &[u16]) -> ChildOutput {
    let mut chunks = Vec::new();
    let mut rest = wire;
    for cut in cuts {
        if rest.is_empty() {
            break;
        }
        let at = usize::from(*cut) % (rest.len() + 1);
        let (head, tail) = rest.split_at(at);
        chunks.push(head.to_vec());
        rest = tail;
    }
    chunks.push(rest.to_vec());
    Box::pin(futures_util::stream::iter(
        chunks.into_iter().map(|chunk| Ok(chunk.into())),
    ))
}

pub fn check(input: &Input) {
    match input {
        Input::RoundTrip { bodies, cuts } => {
            let framing = ContentLengthFraming::new();
            let mut wire = Vec::new();
            for body in bodies {
                let encoded = framing.encode(body);
                wire.extend(encoded.header.unwrap_or_default());
                wire.extend_from_slice(encoded.body.as_bytes());
                wire.extend_from_slice(encoded.trailer);
            }
            let mut frames = FrameReader::new(chunked(&wire, cuts), ContentLengthFraming::new());
            for body in bodies {
                assert_eq!(block_on(frames.next_frame(usize::MAX)).as_deref(), Ok(body.as_str()));
            }
            assert!(block_on(frames.next_frame(usize::MAX)).is_err());
            assert!(frames.ended());
        }
        Input::Raw {
            bytes,
            cuts,
            max_frame_bytes,
        } => {
            let limit = usize::from(*max_frame_bytes);
            let mut frames = FrameReader::new(chunked(bytes, cuts), ContentLengthFraming::new());
            let mut read = 0usize;
            while let Ok(frame) = block_on(frames.next_frame(limit)) {
                // Lossy decoding can only grow invalid bytes into U+FFFD, three
                // bytes each, so a frame within the limit stays within three times it.
                assert!(frame.len() <= limit.saturating_mul(3));
                read += 1;
                assert!(read <= bytes.len(), "every frame consumes at least one byte");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("lsp_frame", check);
    }
}
