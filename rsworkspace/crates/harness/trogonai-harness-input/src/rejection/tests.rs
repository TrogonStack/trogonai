use super::*;

#[test]
fn a_field_is_told_once_and_another_field_is_told_in_its_own_right() {
    let mut notice = RejectionNotice::new();

    assert!(notice.begin(Owner::Composer));
    assert_eq!(notice.owner(), Some(Owner::Composer));

    assert!(!notice.begin(Owner::Composer));
    assert_eq!(notice.owner(), Some(Owner::Composer));

    assert!(notice.begin(Owner::QuestionFreeform));
    assert_eq!(notice.owner(), Some(Owner::QuestionFreeform));
}

#[test]
fn clearing_starts_the_telling_over() {
    let mut notice = RejectionNotice::new();
    assert!(notice.begin(Owner::ApprovalAmendment));

    notice.clear();
    assert_eq!(notice.owner(), None);
    assert!(notice.begin(Owner::ApprovalAmendment));
}
