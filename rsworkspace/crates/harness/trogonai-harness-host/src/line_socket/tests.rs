use super::*;

#[test]
fn only_one_printable_line_within_the_limit_is_admissible() {
    assert!(admissible_line("{}"));
    assert!(admissible_line(&"x".repeat(MAX_LINE_BYTES)));
    for refused in ["", "a\nb", "a\rb", "a\u{1b}b"] {
        assert!(!admissible_line(refused), "{refused:?}");
    }
    assert!(!admissible_line(&"x".repeat(MAX_LINE_BYTES + 1)));
}

#[test]
fn a_host_with_nothing_to_reach_says_so_rather_than_failing_obscurely() {
    let sent = futures_executor::block_on(NoLineSocket.exchange(
        Path::new("/tmp/herdr.sock"),
        "{}\n",
        Duration::from_millis(250),
    ));
    assert_eq!(sent.err(), Some(LineSocketError::Unsupported));
}
