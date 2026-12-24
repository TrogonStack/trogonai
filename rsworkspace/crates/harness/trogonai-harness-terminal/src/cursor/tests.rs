use super::*;

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(NonZeroU64::new(segment).expect("a segment that is not zero"), offset)
}

#[test]
fn cursors_order_by_segment_first_and_then_by_offset() {
    assert!(cursor(1, 900) < cursor(2, 0));
    assert!(cursor(2, 10) < cursor(2, 11));
    assert_eq!(cursor(3, 4), cursor(3, 4));
}

#[test]
fn a_range_runs_forward_inside_one_segment() {
    assert!(RawRange::new(cursor(1, 0), cursor(1, 100)).is_ok());
    assert!(RawRange::new(cursor(1, 100), cursor(1, 100)).is_ok());
    assert_eq!(RawRange::new(cursor(1, 100), cursor(1, 99)), Err(InvalidRawRangeError));
    assert_eq!(RawRange::new(cursor(1, 0), cursor(2, 0)), Err(InvalidRawRangeError));
}

#[test]
fn a_gap_names_bytes_that_are_actually_missing() {
    assert!(RawGap::new(cursor(1, 0), cursor(1, 50)).is_ok());
    assert!(RawGap::new(cursor(1, 0), cursor(4, 0)).is_ok());
    assert_eq!(RawGap::new(cursor(1, 50), cursor(1, 50)), Err(InvalidRawGapError));
    assert_eq!(RawGap::new(cursor(2, 0), cursor(1, 0)), Err(InvalidRawGapError));
}
