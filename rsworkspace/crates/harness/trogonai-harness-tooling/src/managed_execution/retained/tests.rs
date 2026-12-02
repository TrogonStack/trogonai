use super::*;

fn retained(limit: usize, chunks: &[&[u8]]) -> RetainedOutput {
    let mut output = RetainedOutput::new(limit);
    for chunk in chunks {
        output.append(chunk);
    }
    output
}

fn shown(output: &mut RetainedOutput) -> String {
    String::from_utf8(output.pending().to_vec()).expect("what is shown is text")
}

#[test]
fn output_within_the_allowance_is_kept_whole() {
    let mut output = RetainedOutput::new(30);
    assert!(!output.append(b"first line\n"));
    assert!(!output.append(b"second line\n"));

    assert!(!output.is_clipped());
    assert_eq!(shown(&mut output), "first line\nsecond line\n");
}

#[test]
fn past_the_allowance_the_beginning_and_the_end_are_kept_and_the_middle_counted() {
    let mut output = RetainedOutput::new(30);
    let mut dropped = false;
    for chunk in [&b"BEGIN\n"[..], &b"x".repeat(1000), b"\nVERDICT: 3 failed\n"] {
        dropped |= output.append(chunk);
    }

    assert!(dropped);
    assert!(output.is_clipped());
    let text = shown(&mut output);
    assert!(text.starts_with("BEGIN\n"), "{text:?}");
    assert!(text.ends_with("\nVERDICT: 3 failed\n"), "{text:?}");
    // 10 of head and 20 of tail kept from 1025 written.
    assert!(text.contains("xxxx\n[... 995 bytes truncated ...]\nx"), "{text:?}");
}

#[test]
fn the_tail_is_the_last_bytes_however_they_arrived() {
    let mut one_chunk = retained(30, &[b"0123456789abcdefghijklmnopqrstuvwxyz0123456789"]);
    let mut many_chunks = retained(30, &[b"0123", b"456789abcdefghij", b"klmnopqrstuvwxyz0", b"123456789"]);

    assert_eq!(shown(&mut one_chunk), shown(&mut many_chunks));
    assert!(shown(&mut one_chunk).ends_with("qrstuvwxyz0123456789"));
}

#[test]
fn neither_end_is_cut_inside_a_character() {
    // A three-byte character straddles both cut points: the head closes after
    // byte 10, and the tail starts 20 bytes before the end.
    let text = "\u{20ac}".repeat(40);
    for split in [1, 2, 4, 7, 11] {
        let mut output = RetainedOutput::new(30);
        for chunk in text.as_bytes().chunks(split) {
            output.append(chunk);
        }
        let shown = shown(&mut output);
        let (head, rest) = shown.split_once('\n').expect("a marker line");
        let (marker, tail) = rest.split_once('\n').expect("a marker line");

        assert_eq!(head, "\u{20ac}".repeat(3), "split {split}");
        // The tail's twenty bytes, plus the one the head gave back.
        assert_eq!(tail, "\u{20ac}".repeat(7), "split {split}");
        let omitted = text.len() - head.len() - tail.len();
        assert_eq!(marker, format!("[... {omitted} bytes truncated ...]"), "split {split}");
    }
}

#[test]
fn bytes_a_delivery_was_shown_stay_in_place_until_it_commits() {
    let mut output = retained(30, &[b"BEGIN\n", &b"x".repeat(100)]);
    let first = output.pending().to_vec();

    // Output that arrives while the delivery is pending goes after it.
    output.append(&b"y".repeat(100));
    output.append(b"END\n");
    assert!(output.pending().starts_with(&first));

    output.delivered(first.len());
    let next = shown(&mut output);
    assert!(next.starts_with("[... "), "{next:?}");
    assert!(next.ends_with("yyyEND\n"), "{next:?}");
}

#[test]
fn a_committed_delivery_starts_the_next_one_afresh() {
    let mut output = retained(30, &[&b"x".repeat(100)]);
    let first = output.pending().len();
    output.delivered(first);

    assert!(!output.append(b"after\n"));
    assert!(!output.is_clipped());
    assert_eq!(shown(&mut output), "after\n");
}

#[test]
fn a_character_a_delivery_showed_the_start_of_is_finished_in_the_head() {
    // The head (a third of 30 bytes) fills on the first byte of a three-byte
    // character, a delivery is taken there, and the rest of the character and
    // a run past the allowance arrive later.
    let euro = "\u{20ac}".as_bytes();
    let mut output = retained(30, &[b"BEGIN 123", &euro[..1]]);
    let first = output.pending().to_vec();

    output.append(&euro[1..]);
    output.append(&b"x".repeat(100));
    output.append(b"\nEND\n");

    output.delivered(first.len());
    let mut all = first;
    all.extend_from_slice(output.pending());
    let text = String::from_utf8(all).expect("what is shown is text");
    assert!(text.starts_with("BEGIN 123\u{20ac}"), "{text:?}");
    assert!(text.ends_with("\nEND\n"), "{text:?}");
}

#[test]
fn output_that_fits_the_allowance_is_kept_whole_even_across_a_character() {
    // Thirty bytes in a thirty-byte allowance; the head's share ends inside
    // the fourth character.
    let text = "\u{20ac}".repeat(10);
    let mut output = retained(30, &[text.as_bytes()]);

    assert!(!output.is_clipped());
    assert_eq!(shown(&mut output), text);
}

#[test]
fn asking_again_for_a_delivery_that_was_never_taken_holds_no_more() {
    let mut output = retained(30, &[b"BEGIN\n", &b"x".repeat(100)]);
    let first = output.pending().to_vec();
    for _ in 0..50 {
        output.append(&b"y".repeat(100));
        assert_eq!(output.pending(), first.as_slice());
    }
    assert!(output.head.len() + output.tail.len() <= first.len() + 30);

    output.delivered(first.len());
    let next = shown(&mut output);
    assert!(next.starts_with("[... "), "{next:?}");
    assert!(next.ends_with("yyy"), "{next:?}");
}
