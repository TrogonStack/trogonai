use super::*;

#[test]
fn feedback_uses_the_project_issue_tracker() {
    assert_eq!(URL, "https://github.com/TrogonStack/trogonai/issues");
}
