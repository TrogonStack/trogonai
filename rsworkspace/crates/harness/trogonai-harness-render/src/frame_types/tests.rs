use super::*;

#[test]
fn empty_and_inclusive_rectangles_report_their_geometry() {
    assert!(FrameRect::empty().is_empty());
    assert_eq!(FrameRect::empty().height(), 0);
    let rect = FrameRect { top: 3, bottom: 5 };
    assert_eq!(rect.height(), 3);
    assert!(rect.contains_row(3));
    assert!(rect.contains_row(5));
    assert!(!rect.contains_row(2));
}
