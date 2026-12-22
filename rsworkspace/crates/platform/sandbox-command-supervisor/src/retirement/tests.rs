use super::*;

#[test]
#[expect(
    clippy::panic,
    reason = "A failed unit assertion must terminate the test immediately"
)]
fn tokens_and_stats_are_validated() {
    assert!(Token::parse("12:34").is_some());
    assert!(Token::parse("1:34").is_none());
    assert!(Token::parse("12:0").is_none());
    assert!(Token::parse("12").is_none());
    assert!(Token::parse("a:b").is_none());
    let Ok(stat) = parse_stat(b"12 (sh) S 7 12 12 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0 99 0 0") else {
        panic!("valid stat was refused");
    };
    assert_eq!((stat.state, stat.parent, stat.start_time), (b'S', 7, 99));
    assert!(matches!(
        parse_stat(b"12 (sh) Z 7 12 12 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0 99 0 0"),
        Ok(stat) if !live(&stat)
    ));
    assert!(parse_stat(b"12 (sh) S 7").is_err());
    assert!(parse_stat(b"no boundary").is_err());
    assert!(parse_stat(b"12 (sh) S 7 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0").is_err());
}
