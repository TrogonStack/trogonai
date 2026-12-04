use std::io::{Read, Write};
use std::process::{Command, Stdio};

use super::*;

fn limit_of(pid: libc::pid_t) -> io::Result<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::prlimit(pid, libc::RLIMIT_NPROC, std::ptr::null(), &mut limit) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(limit.rlim_cur)
}

#[test]
fn the_arguments_name_the_ends_bubblewrap_inherits() -> io::Result<()> {
    let gate = ProcessGate::open(64)?;
    let [info, block] = gate.inherited_fds();
    assert_eq!(
        gate.args(),
        [
            "--info-fd".to_string(),
            info.to_string(),
            "--block-fd".to_string(),
            block.to_string()
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_reported_process_gets_the_limit_and_is_then_let_go() -> io::Result<()> {
    // Stands in for the sandbox Bubblewrap holds.
    let mut held = Command::new("sleep").arg("60").stdout(Stdio::null()).spawn()?;
    let gate = ProcessGate::open(64)?;
    let mut report = std::fs::File::from(gate.info.write.try_clone()?);
    let mut blocked = std::fs::File::from(gate.block.read.try_clone()?);

    // In two writes, as a report that arrives in pieces would.
    let text = format!("{{\n    \"child-pid\": {},\n    \"mnt-namespace\": 1\n}}\n", held.id());
    let (first, rest) = text.split_at(text.len() / 2);
    report.write_all(first.as_bytes())?;
    let release = tokio::spawn(gate.release());
    tokio::task::yield_now().await;
    report.write_all(rest.as_bytes())?;
    release.await.map_err(io::Error::other)??;

    let limit = limit_of(held.id() as libc::pid_t);
    let mut released = [1u8];
    let read = blocked.read(&mut released);
    held.kill()?;
    held.wait()?;
    assert_eq!(limit?, 64);
    assert_eq!((read?, released), (1, [0]));
    Ok(())
}

#[tokio::test]
async fn a_bubblewrap_that_ends_before_reporting_is_not_an_error() -> io::Result<()> {
    let gate = ProcessGate::open(64)?;
    gate.release().await
}
