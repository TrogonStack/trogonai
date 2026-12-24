use super::*;

#[test]
fn two_ids_are_equal_only_when_their_numbers_are() {
    assert_eq!(UserId::new(501), UserId::new(501));
    assert_ne!(UserId::new(501), UserId::new(0));
    assert_eq!(UserId::new(501).get(), 501);
}

#[test]
fn a_host_with_no_notion_of_an_account_says_so_rather_than_failing_obscurely() {
    assert_eq!(NoCurrentProcess.user(), Err(CurrentProcessError::Unsupported));
}
