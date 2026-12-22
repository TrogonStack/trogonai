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

/// An unreadable stat fails the census wherever the walk meets it — a pinned token, a marked process,
/// or any process in the descendant discovery — instead of omitting the member and certifying a family
/// gone over an incomplete view. The stat reader is injected, because the real census runs as uid 0 in
/// the sandbox's pid namespace, where every stat is readable.
#[test]
#[expect(
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn an_unreadable_stat_fails_the_census_wherever_the_walk_meets_it() {
    // A pinned token whose stat is unreadable is not absent.
    let known = BTreeSet::from([Token::parse("999999:7").expect("token")]);
    let unreadable_pin = |pid: u32| {
        if pid == 999999 {
            Err(StatError::Unproven)
        } else {
            read_stat(pid)
        }
    };
    assert!(find_family_with(unreadable_pin, &known, b"NEVER=matched", std::process::id()).is_err());

    // A marked process whose stat is unreadable is not absent: this process's own exec environment
    // carries the marker, and the injected reader refuses its stat.
    let marker = format!("CARGO_CRATE_NAME={}", env!("CARGO_CRATE_NAME"));
    let self_pid = std::process::id();
    let unreadable_marked = |pid: u32| {
        if pid == self_pid {
            Err(StatError::Unproven)
        } else {
            read_stat(pid)
        }
    };
    assert!(find_family_with(unreadable_marked, &BTreeSet::new(), marker.as_bytes(), 1).is_err());

    // A process in the descendant discovery whose stat is unreadable could be a live descendant:
    // the census cannot prove anything about it.
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("sleep fixture");
    let child_pid = child.id();
    let unreadable_child = move |pid: u32| {
        if pid == child_pid {
            Err(StatError::Unproven)
        } else {
            read_stat(pid)
        }
    };
    assert!(find_family_with(unreadable_child, &BTreeSet::new(), b"NEVER=matched", std::process::id()).is_err());
    let _ = child.kill();
    let _ = child.wait();
}
