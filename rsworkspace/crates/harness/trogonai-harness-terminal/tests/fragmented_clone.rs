//! Parser continuity across terminal grid clones.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_terminal::engine::Grid;

#[test]
fn cloning_a_fragmented_stream_keeps_the_parser_ready_for_its_remaining_bytes() {
    let samples: &[&[u8]] = &[
        b"before\x1b[31mred\x1b[0m after",
        b"\x1b]8;id=sample;https://example.com\x1b\\linked\x1b]8;;\x1b\\",
        "a\u{754c}e\u{301}\u{1f642}z".as_bytes(),
        b"before\x1bPignored payload\x1b\\after",
        b"first\x1b[?2026h\x1b[2Jsecond\x1b[?2026l",
    ];
    for bytes in samples {
        let mut whole = Grid::new(24, 4).expect("valid grid");
        whole.feed(bytes).expect("complete sample");
        for split in 0..=bytes.len() {
            let mut live = Grid::new(24, 4).expect("valid grid");
            live.feed(&bytes[..split]).expect("sample prefix");
            let mut copied = live.clone();
            live.feed(&bytes[split..]).expect("live remainder");
            copied.feed(&bytes[split..]).expect("copied remainder");
            assert_eq!(
                live.render_snapshot(),
                whole.render_snapshot(),
                "live split {split} in {bytes:?}"
            );
            assert_eq!(copied, live, "copied split {split} in {bytes:?}");
        }
    }
}
