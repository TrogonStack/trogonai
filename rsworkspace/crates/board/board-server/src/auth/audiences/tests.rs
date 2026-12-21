use super::accepted_audiences;

#[test]
fn the_primary_audience_alone_is_the_existing_single_audience_config() {
    assert_eq!(accepted_audiences("board", None).unwrap(), ["board"]);
    assert_eq!(accepted_audiences("board", Some("")).unwrap(), ["board"]);
    assert_eq!(accepted_audiences("board", Some(" , ")).unwrap(), ["board"]);
}

#[test]
fn additional_audiences_follow_the_primary_without_blanks_or_repeats() {
    assert_eq!(
        accepted_audiences("board", Some(" console , ,board,console,cli ")).unwrap(),
        ["board", "console", "cli"]
    );
}

#[test]
fn a_blank_primary_audience_is_refused() {
    assert!(accepted_audiences(" ", Some("console")).is_err());
}
