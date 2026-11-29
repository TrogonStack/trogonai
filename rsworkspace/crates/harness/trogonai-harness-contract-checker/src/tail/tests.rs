use super::*;

#[test]
fn repeated_lines_collapse_into_a_count() {
    let mut tail = Tail::default();
    tail.push(b"start\nwarn\nwarn\nwarn\nend\n");
    assert_eq!(tail.finish(), "start\nwarn\n[previous line repeated 2 more times]\nend");
}

#[test]
fn only_the_last_lines_are_kept_and_the_cut_is_marked() {
    let mut tail = Tail::default();
    for index in 0..100 {
        tail.push(format!("line {index}\n").as_bytes());
    }
    let report = tail.finish();
    assert!(report.starts_with("[earlier output omitted]\nline 40\n"));
    assert!(report.ends_with("line 99"));
}

#[test]
fn output_past_the_byte_window_is_forgotten_oldest_first() {
    let mut tail = Tail::default();
    tail.push(&vec![b'a'; KEPT_BYTES]);
    tail.push(b"\nthe reason");
    assert!(tail.finish().ends_with("the reason"));
}
