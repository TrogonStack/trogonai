use super::{MoveIntent, MoveKind};

#[test]
fn a_motion_only_selects_when_it_is_asked_to() {
    let plain = MoveIntent::new(MoveKind::WordLeft);
    assert_eq!(plain.kind(), MoveKind::WordLeft);
    assert!(!plain.extends_selection());
    assert!(MoveIntent::extending(MoveKind::WordLeft).extends_selection());
}
