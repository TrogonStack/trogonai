use super::*;
use crate::linux::tests::{TestResult, isolated};

/// A sleeping process with a readable image and an empty environment.
pub(super) fn sleeping(start_time: u64) -> Stat {
    Stat {
        state: b'S',
        parent: 1,
        kernel_thread: false,
        threads: 1,
        start_time,
        environment_len: Some(0),
    }
}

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
        parse_stat(b"12 (sh) Z 7 12 12 0 -1 0 0 0 0 0 0 0 0 0 0 0 1 0 99 0 0"),
        Ok(stat) if !live(&stat)
    ));
    // A dead leader with another thread left, or one released during the read, has not ended.
    for threads in [0, 2] {
        let line = format!("12 (sh) Z 7 12 12 0 -1 0 0 0 0 0 0 0 0 0 0 0 {threads} 0 99 0 0");
        assert!(matches!(parse_stat(line.as_bytes()), Ok(stat) if live(&stat)));
    }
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
#[expect(
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn unreadable_stat_contract() {
    // A pinned token whose stat is unreadable is not absent.
    let known = BTreeSet::from([Token::parse("999999:7").expect("token")]);
    let unreadable_pin = |pid: u32| {
        if pid == 999999 {
            Err(StatError::Unproven)
        } else {
            read_stat(pid)
        }
    };
    assert!(
        find_family_with(
            unreadable_pin,
            read_environ,
            &known,
            b"NEVER=matched",
            std::process::id(),
            1
        )
        .is_err()
    );

    // A process in the marker walk whose identity cannot be read is not absent: the refusal fires
    // at the walk's identity read, before any environment is consulted.
    let mut marked_child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .env("UNIT", "marked")
        .spawn()
        .expect("identity sleep fixture");
    let marked_pid = marked_child.id();
    // Only the first read of the marked child refuses: that is the marker walk's identity read,
    // so removing the marker arm makes the walk skip the child and the later descendant discovery
    // sees a readable stat instead — the assertion then fails, proving the marker arm itself.
    let marked_reads = std::cell::Cell::new(0);
    let unreadable_marked = move |pid: u32| {
        if pid == marked_pid {
            marked_reads.set(marked_reads.get() + 1);
            if marked_reads.get() == 1 {
                return Err(StatError::Unproven);
            }
        }
        read_stat(pid)
    };
    // The root predates every other process in the view, so a concurrent test's hidden environment
    // is skipped as a sidecar and only the marked child's unreadable stat can fail the walk.
    assert!(
        find_family_with(
            unreadable_marked,
            read_environ,
            &BTreeSet::new(),
            b"UNIT=marked",
            std::process::id(),
            u64::MAX
        )
        .is_err()
    );
    let _ = marked_child.kill();
    let _ = marked_child.wait();

    // A genuinely marked process whose stat becomes unreadable at the walk's confirmation read is
    // not absent either: the marker matched, but the census cannot bind it to a live identity.
    let mut confirm_child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .env("UNIT", "marked")
        .spawn()
        .expect("marked sleep fixture");
    let confirm_pid = confirm_child.id();
    // The first read returns the real identity, the second — the confirmation after the marker
    // matched — refuses, and later reads (the descendant discovery) are readable again, so only
    // the confirmation refusal can fail this walk.
    let confirm_reads = std::cell::Cell::new(0);
    let unreadable_confirm = move |pid: u32| {
        if pid == confirm_pid {
            confirm_reads.set(confirm_reads.get() + 1);
            if confirm_reads.get() == 2 {
                return Err(StatError::Unproven);
            }
        }
        read_stat(pid)
    };
    assert!(
        find_family_with(
            unreadable_confirm,
            read_environ,
            &BTreeSet::new(),
            b"UNIT=marked",
            std::process::id(),
            u64::MAX
        )
        .is_err()
    );
    let _ = confirm_child.kill();
    let _ = confirm_child.wait();

    // A process in the descendant discovery whose stat is unreadable could be a live descendant:
    // the census cannot prove anything about it. The refusal is on the child's second read — the
    // first is the marker walk's identity read, which the unmarked child passes — so only the
    // descendant discovery's refusal can fail this walk.
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("sleep fixture");
    let child_pid = child.id();
    let child_reads = std::cell::Cell::new(0);
    let unreadable_child = move |pid: u32| {
        if pid == child_pid {
            child_reads.set(child_reads.get() + 1);
            if child_reads.get() == 2 {
                return Err(StatError::Unproven);
            }
        }
        read_stat(pid)
    };
    assert!(
        find_family_with(
            unreadable_child,
            read_environ,
            &BTreeSet::new(),
            b"NEVER=matched",
            std::process::id(),
            1
        )
        .is_err()
    );
    let _ = child.kill();
    let _ = child.wait();
}

/// A marker match binds to the process whose identity the census read: a PID reused inside the
/// discovery window can never stand in for the marked process, and a hidden environment on a process
/// that predates the root command is a pre-launch sidecar rather than a member.
#[expect(
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn marker_binding_contract() {
    let marker = b"UNIT=marked";
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .env("UNIT", "marked")
        .spawn()
        .expect("sleep fixture");
    let child_pid = child.id();
    let child_start = read_stat(child_pid).expect("child stat").start_time;
    // A consistent marker match pins the marked process's exact identity.
    let consistent = move |pid: u32| {
        if pid == child_pid {
            Ok(sleeping(child_start))
        } else {
            read_stat(pid)
        }
    };
    let marked_environment = move |pid: u32| {
        if pid == child_pid {
            Ok(b"PATH=/bin\0UNIT=marked\0".to_vec())
        } else {
            read_environ(pid)
        }
    };
    let (family, hidden) = find_family_with(consistent, marked_environment, &BTreeSet::new(), marker, 1, u64::MAX)
        .expect("a consistent marker match is a family member");
    assert!(!hidden, "a readable environment proves nothing hidden");
    assert!(family.contains(&Token::parse(&format!("{child_pid}:{child_start}")).expect("token")));

    // The identity changed between the marker read and the pin — the PID was reused inside the
    // discovery window — so the census certifies nothing.
    let reads = std::cell::Cell::new(0);
    let reused = move |pid: u32| {
        if pid == child_pid {
            reads.set(reads.get() + 1);
            Ok(sleeping(if reads.get() == 1 { child_start } else { child_start + 1 }))
        } else {
            read_stat(pid)
        }
    };
    assert!(find_family_with(reused, marked_environment, &BTreeSet::new(), marker, 1, u64::MAX).is_err());

    // A hidden environment on a process that predates the root command is a pre-launch sidecar:
    // the census skips it. The same hidden environment on a process the launch could have created
    // fails closed.
    // Every other environment is empty and readable, so only the child's hidden environment can
    // make the family unprovable and concurrent test processes cannot interfere.
    let hidden_environment = move |pid: u32| {
        if pid == child_pid {
            Err(StatError::Unproven)
        } else {
            Ok(Vec::new())
        }
    };
    let early_sidecar = move |pid: u32| {
        if pid == child_pid {
            Ok(sleeping(50))
        } else {
            read_stat(pid)
        }
    };
    let late_process = move |pid: u32| {
        if pid == child_pid {
            Ok(sleeping(500))
        } else {
            read_stat(pid)
        }
    };
    // The root command started at 100: a hidden process from before it is a sidecar, and the family
    // stays provable.
    let (family, hidden) = find_family_with(early_sidecar, hidden_environment, &BTreeSet::new(), marker, 1, 100)
        .expect("a pre-root sidecar never makes the family unprovable");
    assert!(!hidden && family.is_empty());
    // The same hidden environment on a process the launch could have created leaves the family
    // unprovable: the census retires what it can see but reports it cannot prove absence.
    let (family, hidden) = find_family_with(late_process, hidden_environment, &BTreeSet::new(), marker, 1, 100)
        .expect("a hidden environment is retired around, not a census failure");
    assert!(hidden && family.is_empty());
    let _ = child.kill();
    let _ = child.wait();
}

fn worker_an_unreadable_stat_fails_the_census_wherever_the_walk_meets_it() -> TestResult {
    isolated(
        "retirement::tests::an_unreadable_stat_fails_the_census_wherever_the_walk_meets_it",
        || {
            unreadable_stat_contract();
            Ok(())
        },
    )
}

#[test]
fn an_unreadable_stat_fails_the_census_wherever_the_walk_meets_it() -> TestResult {
    worker_an_unreadable_stat_fails_the_census_wherever_the_walk_meets_it()
}

fn worker_a_marker_match_binds_to_the_identity_the_census_read() -> TestResult {
    isolated(
        "retirement::tests::a_marker_match_binds_to_the_identity_the_census_read",
        || {
            marker_binding_contract();
            Ok(())
        },
    )
}

#[test]
fn a_marker_match_binds_to_the_identity_the_census_read() -> TestResult {
    worker_a_marker_match_binds_to_the_identity_the_census_read()
}

/// The census contracts own child processes, so they run in a worker of their own: in the shared test
/// process, the custody of a concurrent kernel worker would retire those children as its own leftovers.
pub(crate) fn dispatch_worker(name: &str) -> Option<TestResult> {
    match name {
        "retirement::tests::an_unreadable_stat_fails_the_census_wherever_the_walk_meets_it" => {
            Some(worker_an_unreadable_stat_fails_the_census_wherever_the_walk_meets_it())
        }
        "retirement::tests::a_marker_match_binds_to_the_identity_the_census_read" => {
            Some(worker_a_marker_match_binds_to_the_identity_the_census_read())
        }
        _ => None,
    }
}
