use trogonai_harness_host::Position;

use super::*;

fn error(message: &str, line: u32) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        start: Position { line, column: 1 },
        end: Position { line, column: 2 },
        code: None,
        source: Some("rustc".to_owned()),
        message: message.to_owned(),
    }
}

#[test]
fn an_error_that_moved_lines_persists_and_only_a_new_one_is_listed() {
    let previous = vec![error("old", 3)];
    let current = vec![error("old", 9), error("new", 4)];
    let file = changes(Path::new("/w/a.rs"), "ra".to_owned(), &current, Some(&previous));
    assert_eq!(file.listed, vec![error("new", 4)]);
    assert_eq!(file.persisting, 1);
    assert_eq!(file.resolved, 0);
    assert!(!file.without_baseline);
}

#[test]
fn a_fixed_error_is_counted_as_resolved() {
    let previous = vec![error("old", 3), error("old", 5)];
    let current = vec![error("old", 3)];
    let file = changes(Path::new("/w/a.rs"), "ra".to_owned(), &current, Some(&previous));
    assert!(file.listed.is_empty());
    assert_eq!(file.persisting, 1);
    assert_eq!(file.resolved, 1);
}

#[test]
fn without_anything_to_compare_against_everything_is_listed_and_said_so() {
    let current = vec![error("x", 1)];
    let file = changes(Path::new("/w/a.rs"), "ra".to_owned(), &current, None);
    assert_eq!(file.listed, current);
    assert!(file.without_baseline);
}
