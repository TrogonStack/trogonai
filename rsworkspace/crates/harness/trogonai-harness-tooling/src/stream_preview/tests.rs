use super::*;

fn preview(max_bytes: usize, chunks: &[&str]) -> StreamPreviewSnapshot {
    let mut preview = StreamPreview::new(max_bytes);
    for chunk in chunks {
        preview.append(chunk.as_bytes());
    }
    preview.finish()
}

#[test]
fn a_stream_short_enough_to_show_is_shown_whole() {
    let snapshot = preview(16, &["hello ", "world"]);

    assert!(!snapshot.is_truncated());
    assert_eq!(snapshot.envelope("stdout"), "<stdout>\nhello world\n</stdout>\n");
}

#[test]
fn the_beginning_and_the_end_survive_a_flood_and_the_middle_is_counted() {
    let snapshot = preview(8, &["HEAD", "0123456789ab", "TAIL"]);

    assert!(snapshot.is_truncated());
    assert_eq!(snapshot.total_bytes(), 20);
    assert_eq!(
        snapshot.envelope("stdout"),
        "<stdout>\nHEAD\n[... 12 bytes truncated ...]\nTAIL\n</stdout>\n"
    );
}

#[test]
fn a_command_that_said_nothing_gets_no_envelope_to_read() {
    let snapshot = preview(16, &[]);

    assert_eq!(snapshot.envelope("stderr"), "");
    assert_eq!(preview(16, &[""]).envelope("stderr"), "");
}

#[test]
fn what_a_run_costs_to_watch_does_not_grow_with_what_it_writes() {
    let mut preview = StreamPreview::new(8);
    for _ in 0..1000 {
        preview.append(b"0123456789");
    }
    let snapshot = preview.finish();

    assert_eq!(snapshot.total_bytes(), 10_000);
    assert_eq!(snapshot.head.len(), 4);
    assert_eq!(snapshot.tail.len(), 4);
}

#[test]
fn the_tail_is_the_last_bytes_however_they_arrived() {
    let one_chunk = preview(8, &["0123456789abcdefghij"]);
    let many_chunks = preview(8, &["0123", "456789ab", "cdefghij"]);

    assert_eq!(one_chunk.tail, b"ghij");
    assert_eq!(many_chunks.tail, b"ghij");
    assert_eq!(one_chunk.envelope("stdout"), many_chunks.envelope("stdout"));
}

#[test]
fn a_preview_that_keeps_nothing_still_says_how_much_it_dropped() {
    let snapshot = preview(0, &["everything"]);

    assert!(snapshot.is_truncated());
    assert_eq!(
        snapshot.envelope("stdout"),
        "<stdout>\n[... 10 bytes truncated ...]\n</stdout>\n"
    );
}

#[test]
fn output_the_model_cannot_read_is_described_rather_than_sent() {
    let mut preview = StreamPreview::new(16);
    preview.append(&[0xff, 0xfe, 0x00]);
    let snapshot = preview.finish();

    assert_eq!(
        snapshot.envelope("stdout"),
        "<stdout>\nbinary or non-utf8 tool output omitted (3 bytes)\n</stdout>\n"
    );
}

#[test]
fn text_that_already_ends_a_line_is_not_given_a_second_one() {
    let snapshot = preview(16, &["done\n"]);

    assert_eq!(snapshot.envelope("stdout"), "<stdout>\ndone\n</stdout>\n");
}

#[test]
fn neither_kept_end_is_cut_inside_a_character() {
    // Seven three-byte characters: the four-byte head and the four-byte tail
    // each end partway through one.
    let snapshot = preview(8, &["\u{20ac}".repeat(7).as_str()]);

    assert_eq!(
        snapshot.envelope("stdout"),
        "<stdout>\n\u{20ac}\n[... 15 bytes truncated ...]\n\u{20ac}\n</stdout>\n"
    );
}
