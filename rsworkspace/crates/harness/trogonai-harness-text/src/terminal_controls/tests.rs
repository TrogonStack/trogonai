use super::*;

fn stripped(chunks: &[&[u8]]) -> Vec<u8> {
    let mut filter = TerminalControlFilter::default();
    let mut out = Vec::new();
    for chunk in chunks {
        filter.push(chunk, &mut out);
    }
    filter.finish(&mut out);
    out
}

#[test]
fn output_without_escapes_or_returns_is_borrowed_unchanged() {
    assert!(matches!(
        strip_terminal_controls(b"plain\ttext\n"),
        Cow::Borrowed(b"plain\ttext\n")
    ));
}

#[test]
fn sgr_csi_osc_and_two_byte_sequences_are_removed_wherever_reads_split_them() {
    let raw: &[u8] = b"\x1b[1;32mok\x1b[0m \x1b]8;;https://example.test\x1b\\link\x1b]8;;\x1b\\ \
            \x1b]0;title\x07\x1b7\x1b8\x1b(B\x1bPq#0\x1b\\done\n";
    let whole = stripped(&[raw]);
    assert_eq!(whole, b"ok link done\n");
    for split in 0..raw.len() {
        assert_eq!(stripped(&[&raw[..split], &raw[split..]]), whole, "split at {split}");
    }
}

#[test]
fn a_return_redraws_the_line_only_once_something_is_written_over_it() {
    assert_eq!(stripped(&[b"10%\r50%\r100%\n"]), b"100%\n");
    assert_eq!(
        stripped(&[b"kept\r\x1b[0m\n"]),
        b"kept\n",
        "resetting a color after the return writes nothing over the line"
    );
    assert_eq!(stripped(&[b"crlf\r\n"]), b"crlf\n");
    assert_eq!(stripped(&[b"tail\r"]), b"tail");
    assert_eq!(stripped(&[b"gone\r\x1b[K\n"]), b"\n");
    assert_eq!(stripped(&[b"gone\x1b[2Knew\n"]), b"new\n");
    assert_eq!(
        stripped(&[b"stays\x1b[K\n"]),
        b"stays\n",
        "erasing from the end of a line erases nothing"
    );
}

#[test]
fn what_begins_no_sequence_is_passed_on_to_be_escaped() {
    assert_eq!(stripped(&[b"a\x1b\x01b"]), b"a\x1b\x01b");
    assert_eq!(stripped(&[b"a\x1b[31"]), b"a\x1b[31");
    assert_eq!(stripped(&[b"a\x1b[3\nb\n"]), b"a\x1b[3\nb\n");
    assert_eq!(stripped(&[b"a\x1b]0;no end\nb\n"]), b"a\x1b]0;no end\nb\n");
}

#[test]
fn an_unterminated_string_cannot_swallow_the_output_after_it() {
    let mut raw = b"\x1b]".to_vec();
    raw.extend(std::iter::repeat_n(b'x', MAX_CONTROL_STRING_BYTES + 10));
    let out = stripped(&[&raw]);
    assert_eq!(out.len(), raw.len(), "every byte is shown");
    assert!(out.starts_with(b"\x1b]x"));
}

#[test]
fn a_long_line_is_released_before_its_newline_arrives() {
    let mut filter = TerminalControlFilter::default();
    let mut out = Vec::new();
    filter.push(&vec![b'x'; MAX_HELD_LINE_BYTES], &mut out);
    assert_eq!(out.len(), MAX_HELD_LINE_BYTES);
    filter.push(b"short", &mut out);
    assert_eq!(out.len(), MAX_HELD_LINE_BYTES, "a short line waits for its end");
}
