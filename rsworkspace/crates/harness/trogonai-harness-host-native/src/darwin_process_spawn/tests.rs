use std::io::Read;
use std::os::fd::IntoRawFd;
use std::time::Duration;

use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::Pid;

use super::*;

#[test]
fn inherited_fd_targets_stay_high_and_never_reuse_the_source_number() {
    for source in [
        0,
        3,
        PREFERRED_INHERITED_FD_TARGET,
        PREFERRED_INHERITED_FD_TARGET + 1,
        255,
    ] {
        let selected = inherited_fd_target(source);
        assert!(selected >= PREFERRED_INHERITED_FD_TARGET);
        assert_ne!(selected, source);
    }

    let (read, write) = cloexec_pipe().expect("pipe");
    let _read = read;
    let source = write.as_raw_fd();
    let target = inherited_fd_target(source);
    assert_ne!(source, target);
    assert!(target >= PREFERRED_INHERITED_FD_TARGET);
}

#[test]
fn an_explicit_inherited_descriptor_lands_on_the_high_target_not_the_source() {
    let (read, write) = cloexec_pipe().expect("pipe");
    let _read = read;
    let source = write.as_raw_fd();

    let child = spawn_inheriting_fd(
        &InheritingSpawnOptions {
            argv: &[
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "test -e /dev/fd/$2 && ! test -e /dev/fd/$1".to_owned(),
                "sh".to_owned(),
                source.to_string(),
                inherited_fd_target(source).to_string(),
            ],
            stdin: SpawnStdio::Null,
            stdout: SpawnStdio::Null,
            stderr: SpawnStdio::Null,
            env: None,
            pgid: None,
            start_suspended: false,
        },
        source,
    )
    .expect("spawn");

    wait_exited(child.pid, 0);
}

#[test]
fn an_inherited_descriptor_survives_bash_script_execution() {
    let (read, write) = cloexec_pipe().expect("pipe");
    let _read = read;
    let source = write.as_raw_fd();
    let target = inherited_fd_target(source);

    let tree = crate::scratch::TempTree::new("darwin-inherit-fd");
    let script = tree.path("inherit-fd.sh");
    std::fs::write(&script, b"#!/bin/bash\n/bin/sh -c 'test -p /dev/fd/$1' sh \"$1\"\n").expect("script");
    let script = std::fs::canonicalize(script).expect("absolute script path");

    let child = spawn_inheriting_fd(
        &InheritingSpawnOptions {
            argv: &[
                "/bin/bash".to_owned(),
                script.to_string_lossy().into_owned(),
                target.to_string(),
            ],
            stdin: SpawnStdio::Null,
            stdout: SpawnStdio::Null,
            stderr: SpawnStdio::Null,
            env: None,
            pgid: None,
            start_suspended: false,
        },
        source,
    )
    .expect("spawn");

    wait_exited(child.pid, 0);
}

#[test]
fn spawn_with_a_replaced_environment_sees_only_what_it_names() {
    let child = spawn_inheriting_fd(
        &InheritingSpawnOptions {
            argv: &[
                "sh".to_owned(),
                "-c".to_owned(),
                "printf '%s:%s' \"$TROGONAI_SPAWN_CONTRACT\" \"$PATH\"".to_owned(),
            ],
            stdin: SpawnStdio::Null,
            stdout: SpawnStdio::Pipe,
            stderr: SpawnStdio::Pipe,
            env: Some(&[
                ("PATH".to_owned(), "/not/a/search/path".to_owned()),
                ("TROGONAI_SPAWN_CONTRACT".to_owned(), "child-only".to_owned()),
            ]),
            pgid: None,
            start_suspended: false,
        },
        unused_pipe_end(),
    )
    .expect("spawn");

    let pid = child.pid;
    let output = read_stdio(child);
    assert_eq!(output.0, b"child-only:/not/a/search/path");
    assert!(output.1.is_empty());
    wait_exited(pid, 0);
}

fn unused_pipe_end() -> i32 {
    let (read, write) = cloexec_pipe().expect("pipe");
    drop(read);
    write.into_raw_fd()
}

fn read_stdio(mut child: InheritedSpawnChild) -> (Vec<u8>, Vec<u8>) {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(out) = child.stdout.take() {
        let mut file = std::fs::File::from(out);
        let _ = file.read_to_end(&mut stdout);
    }
    if let Some(err) = child.stderr.take() {
        let mut file = std::fs::File::from(err);
        let _ = file.read_to_end(&mut stderr);
    }
    (stdout, stderr)
}

fn wait_exited(pid: u32, expected: i32) {
    let pid = Pid::from_raw(i32::try_from(pid).expect("pid"));
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match waitpid(pid, None) {
            Ok(WaitStatus::Exited(_, code)) => {
                assert_eq!(code, expected);
                return;
            }
            Ok(WaitStatus::Signaled(_, signal, _)) => {
                panic!("unexpected signal {signal:?}");
            }
            Ok(_) if std::time::Instant::now() < deadline => continue,
            Ok(_) => panic!("timed out waiting for {pid:?}"),
            Err(error) => panic!("wait failed: {error}"),
        }
    }
}
