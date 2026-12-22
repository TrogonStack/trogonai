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
        parse_stat(b"12 (sh) Z 7 12 12 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 99 0 0"),
        Ok(stat) if !live(&stat)
    ));
    assert!(parse_stat(b"12 (sh) S 7").is_err());
    assert!(parse_stat(b"no boundary").is_err());
    assert!(parse_stat(b"12 (sh) S 7 0").is_err());
    // A kernel thread's zero start time is a valid stat, never an unprovable read: the census walks
    // skip such processes by identity instead of failing the whole census on them.
    let kthreadd = parse_stat(b"2 (kthreadd) S 0 0 0 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0");
    assert!(matches!(&kthreadd, Ok(stat) if stat.start_time == 0 && stat.parent == 0));
    assert!(
        Token::parse("2:0").is_none(),
        "a zero start time is not a pinnable identity"
    );
}
