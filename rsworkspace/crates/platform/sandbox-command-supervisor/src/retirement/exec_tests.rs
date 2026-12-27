use super::tests::sleeping;
use super::*;

const TARGET_START: u64 = 500;

/// Censuses a view that holds this process alone, with one scripted environment read and stat per
/// attempt. The last script entry repeats. Returns whether the process was found marked, and whether
/// the census called the family unprovable.
fn census_of(script: &[(&'static [u8], Stat)], root_start: u64) -> Result<(bool, bool), ()> {
    let target = std::process::id();
    let attempts = std::cell::Cell::new(0_usize);
    let step = |attempt: usize| &script[attempt.min(script.len() - 1)];
    let read = |pid: u32| {
        if pid == target {
            Ok(step(attempts.get().saturating_sub(1)).1)
        } else {
            Err(StatError::Absent)
        }
    };
    let environ = |_: u32| {
        let (environment, _) = step(attempts.get());
        attempts.set(attempts.get() + 1);
        Ok(environment.to_vec())
    };
    let settled = |pid: u32| settled_environ(read, environ, pid);
    let (family, unprovable) = find_family_with(read, settled, &BTreeSet::new(), b"UNIT=marked", 1, root_start)?;
    Ok((family.iter().any(|token| token.pid == target), unprovable))
}

const WHOLE: &[u8] = b"PATH=/bin\0UNIT=marked\0";

fn settled(environment: &[u8]) -> Stat {
    Stat {
        environment_len: Some(environment.len()),
        ..sleeping(TARGET_START)
    }
}

fn mid_exec() -> Stat {
    Stat {
        environment_len: None,
        ..sleeping(TARGET_START)
    }
}

#[test]
fn an_environment_that_execve_hides_is_read_again() {
    // The bounds of the environment are not published yet.
    assert_eq!(
        census_of(&[(b"", mid_exec()), (WHOLE, settled(WHOLE))], 1),
        Ok((true, false))
    );
    // The exec finished between the environment read and the stat.
    assert_eq!(
        census_of(&[(b"", settled(WHOLE)), (WHOLE, settled(WHOLE))], 1),
        Ok((true, false))
    );
    // The old image went away in the middle of the read, before the marker.
    assert_eq!(
        census_of(&[(b"PATH=/bin", settled(WHOLE)), (WHOLE, settled(WHOLE))], 1),
        Ok((true, false))
    );
    // Another thread's exec killed the leader and has not taken over its PID yet.
    let superseded = Stat {
        state: b'Z',
        threads: 2,
        ..mid_exec()
    };
    assert_eq!(
        census_of(&[(b"", superseded), (WHOLE, settled(WHOLE))], 1),
        Ok((true, false))
    );
}

#[test]
fn an_environment_that_never_settles_leaves_the_family_unprovable() {
    assert_eq!(census_of(&[(b"", mid_exec())], 1), Ok((false, true)));
    // A process older than the root command is a sidecar whether or not its environment is readable.
    assert_eq!(census_of(&[(b"", mid_exec())], TARGET_START + 1), Ok((false, false)));
}

#[test]
fn an_environment_that_is_empty_or_absent_proves_the_process_unmarked() {
    assert_eq!(census_of(&[(b"", settled(b""))], 1), Ok((false, false)));
    let kernel_thread = Stat {
        kernel_thread: true,
        ..mid_exec()
    };
    assert_eq!(census_of(&[(b"", kernel_thread)], 1), Ok((false, false)));
    let ended = Stat {
        state: b'Z',
        ..mid_exec()
    };
    assert_eq!(census_of(&[(b"", mid_exec()), (b"", ended)], 1), Ok((false, false)));
}
