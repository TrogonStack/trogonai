use super::*;

fn bytes_marker(omitted: usize) -> String {
    format!("[{omitted} omitted]")
}

#[test]
fn text_that_fits_is_borrowed_unchanged() {
    let clipped = clip_head_tail("short", 64, bytes_marker);
    assert!(matches!(clipped.text, Cow::Borrowed("short")));
    assert_eq!(clipped.omitted_bytes, 0);
}

#[test]
fn long_text_keeps_both_ends_and_names_the_gap() {
    let text = format!("first line\n{}\nFINAL: 3 failed", "x".repeat(10_000));
    let clipped = clip_head_tail(&text, 300, bytes_marker);
    assert!(clipped.text.len() <= 300, "{} bytes", clipped.text.len());
    assert!(clipped.text.starts_with("first line\n"));
    assert!(clipped.text.ends_with("FINAL: 3 failed"));
    assert!(clipped.text.contains(&format!("[{} omitted]", clipped.omitted_bytes)));
    let marker = bytes_marker(clipped.omitted_bytes);
    assert_eq!(clipped.text.len() - marker.len() + clipped.omitted_bytes, text.len());
}

#[test]
fn the_tail_gets_about_two_thirds_of_the_room() {
    let text = "a".repeat(1000) + &"b".repeat(1000);
    let clipped = clip_head_tail(&text, 300 + bytes_marker(2000).len(), bytes_marker);
    assert_eq!(clipped.text.matches('a').count(), 100);
    assert_eq!(clipped.text.matches('b').count(), 200);
}

#[test]
fn cuts_never_split_a_character() {
    let text = "\u{1f642}".repeat(1000);
    let clipped = clip_head_tail(&text, 101, bytes_marker);
    let marker = bytes_marker(clipped.omitted_bytes);
    let (head, tail) = clipped.text.split_once(&marker).expect("marker between the ends");
    assert!(head.chars().all(|c| c == '\u{1f642}'));
    assert!(tail.chars().all(|c| c == '\u{1f642}'));
    assert_eq!(head.len() + tail.len() + clipped.omitted_bytes, text.len());
}

#[test]
fn a_cap_with_no_room_for_text_yields_the_marker_alone() {
    let text = "a".repeat(100);
    let clipped = clip_head_tail(&text, 4, bytes_marker);
    assert_eq!(clipped.text, "[100 omitted]");
    assert_eq!(clipped.omitted_bytes, 100);
}

#[test]
fn a_buffer_keeps_the_start_and_the_latest_output_across_chunks() {
    let mut buffer = HeadTailBuffer::new(30);
    for index in 0..100 {
        buffer.push(format!("line {index}\n").as_bytes());
    }
    assert!(buffer.is_clipped());
    let parts = buffer.parts();
    assert!(parts.head.starts_with("line 0\n"));
    assert!(parts.tail.ends_with("line 99\n"));
    assert_eq!(parts.head.len() + parts.tail.len(), 30);
}

#[test]
fn a_character_split_between_chunks_comes_back_whole() {
    let mut buffer = HeadTailBuffer::new(64);
    let text = "caf\u{e9}";
    let (first, second) = text.as_bytes().split_at(4);
    buffer.push(first);
    buffer.push(second);
    assert!(!buffer.is_clipped());
    assert_eq!(buffer.parts().join(bytes_marker), text);
}

#[test]
fn line_safe_moves_both_edges_to_line_ends() {
    let mut buffer = HeadTailBuffer::new(30);
    for index in 0..100 {
        buffer.push(format!("line {index}\n").as_bytes());
    }
    let parts = buffer.parts().line_safe();
    assert!(parts.head.ends_with('\n'));
    assert!(parts.tail.starts_with("line "));
    let total: usize = (0..100).map(|index| format!("line {index}\n").len()).sum();
    assert_eq!(parts.head.len() + parts.omitted_bytes + parts.tail.len(), total);
}

#[test]
fn line_safe_keeps_a_final_line_longer_than_the_tail() {
    let mut buffer = HeadTailBuffer::new(30);
    buffer.push(b"first\n");
    buffer.push(format!("{}FINAL: 3 failed\n", "x".repeat(100)).as_bytes());
    let parts = buffer.parts().line_safe();
    assert!(parts.head.starts_with("first\n"));
    assert!(parts.tail.ends_with("FINAL: 3 failed\n"), "{parts:?}");
}

#[test]
fn line_safe_keeps_lines_that_were_cut_exactly_at_their_ends() {
    let mut buffer = HeadTailBuffer::new(30);
    buffer.push(b"aaaaaaaaaa");
    buffer.push(format!("\n{}\n", "x".repeat(100)).as_bytes());
    buffer.push(b"line one\nverdict:ok\n");
    let parts = buffer.parts().line_safe();
    assert_eq!(parts.head, "aaaaaaaaaa");
    assert_eq!(parts.tail, "line one\nverdict:ok\n");
}
