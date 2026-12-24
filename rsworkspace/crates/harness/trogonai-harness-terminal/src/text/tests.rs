use super::*;

#[test]
fn each_kind_of_text_carries_its_own_bound() {
    assert_eq!(AuthorityText::MAX_BYTES, 4096);
    assert_eq!(CommandText::MAX_BYTES, 64 * 1024);
    assert_eq!(MatchPattern::MAX_BYTES, 4096);
    assert_eq!(ShellPath::MAX_BYTES, 4096);
}

#[test]
fn text_that_ends_early_is_refused_whatever_it_is_for() {
    assert_eq!(MatchPattern::new("watch\0er"), Err(NotBoundedTextError));
    assert_eq!(MatchPattern::new(""), Err(NotBoundedTextError));
    assert_eq!(
        MatchPattern::new("m".repeat(MatchPattern::MAX_BYTES + 1)),
        Err(NotBoundedTextError)
    );
    assert_eq!(
        MatchPattern::new("m".repeat(MatchPattern::MAX_BYTES))
            .expect("a pattern at its bound")
            .as_str()
            .len(),
        MatchPattern::MAX_BYTES
    );
}

#[test]
fn text_reads_back_as_what_was_written() {
    let path = ShellPath::new("/bin/zsh").expect("a shell path");
    assert_eq!(path.as_str(), "/bin/zsh");
    assert_eq!(path.to_string(), "/bin/zsh");
}
