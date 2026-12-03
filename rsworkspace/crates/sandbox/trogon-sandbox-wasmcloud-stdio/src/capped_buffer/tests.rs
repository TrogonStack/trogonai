use super::*;

#[test]
fn keeps_everything_under_the_cap() {
    let mut b = CappedBuffer::new(8);
    b.push(b"abc");
    b.push(b"de");
    assert_eq!(b.take(), (b"abcde".to_vec(), false));
}

#[test]
fn exactly_the_cap_is_not_truncated() {
    let mut b = CappedBuffer::new(4);
    b.push(b"abcd");
    assert_eq!(b.take(), (b"abcd".to_vec(), false));
}

#[test]
fn drops_the_overflow_and_flags_it() {
    let mut b = CappedBuffer::new(4);
    b.push(b"abc");
    b.push(b"defg");
    b.push(b"h");
    assert_eq!(b.take(), (b"abcd".to_vec(), true));
}

#[test]
fn zero_cap_keeps_nothing() {
    let mut b = CappedBuffer::new(0);
    b.push(b"x");
    assert_eq!(b.take(), (Vec::new(), true));
}

#[test]
fn empty_push_never_truncates() {
    let mut b = CappedBuffer::new(0);
    b.push(b"");
    assert_eq!(b.take(), (Vec::new(), false));
}

#[test]
fn take_resets_for_the_next_run() {
    let mut b = CappedBuffer::new(2);
    b.push(b"abc");
    let _ = b.take();
    b.push(b"z");
    assert_eq!(b.take(), (b"z".to_vec(), false));
}
