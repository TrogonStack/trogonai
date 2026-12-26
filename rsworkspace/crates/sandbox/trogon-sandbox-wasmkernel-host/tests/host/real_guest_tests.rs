//! The host against a real guest.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::constants::{OTHER, OTHER_DIGEST, RUN};
use crate::support::{Folders, Host, Ran, TestResult, env_of, host, path, request, root_sh, text};
use sha2::{Digest as _, Sha256};
use trogon_sandbox_contract::{Digest, OutputStream, OutputTruncation};
use trogon_sandbox_wasmkernel_protocol::{
    ErrorCode, Exit, Exited, HostMessage, Opened, OutputLimit, RequestId, RunRequest, TimeLimit, Who, WorkerMessage,
};

fn limit(limit: Duration) -> TestResult<TimeLimit> {
    Ok(TimeLimit::new(limit)?)
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn a_command_reaches_the_guest_as_it_was_given() -> TestResult {
    let folders = Folders::new()?;
    let mut host = folders.start("state", &[])?;
    let args = [
        "", "a b", "it's", "\"q\"", "$HOME", "$(id)", "`id`", "\\'", "a\nb\n", "-n", "--", "*", "é",
    ];
    let command: Vec<&str> = ["printf", r"%s\0"].into_iter().chain(args).collect();
    let ran = host.run(request(&command)?, b"")?;
    let got = String::from_utf8(ran.stdout)?;
    assert_eq!(got.split_terminator('\0').collect::<Vec<_>>(), args);

    host.sh(r#"mkdir -p '/tmp/a b' /home/user/- && cd /home/user/- &&
        printf '#!/bin/sh\necho dashed "$@"\n' > ./-x && chmod +x ./-x"#)?;
    let in_folder = |cwd| -> TestResult<RunRequest> {
        Ok(RunRequest {
            cwd: Some(path(cwd)?),
            ..request(&["pwd"])?
        })
    };
    assert_eq!(host.run(in_folder("/tmp/a b")?, b"")?.stdout, b"/tmp/a b\n");
    assert_eq!(host.run(in_folder("-")?, b"")?.stdout, b"/home/user/-\n");
    let dashed = RunRequest {
        env: env_of("PATH", "/home/user/-")?,
        ..request(&["-x", "true"])?
    };
    assert_eq!(host.run(dashed, b"")?.stdout, b"dashed true\n");

    let stdin: Vec<u8> = (0..=255).cycle().take(200_000).collect();
    let ran = host.run(request(&["cat"])?, &stdin)?;
    assert!(ran.stdout == stdin && ran.stderr.is_empty(), "{:?}", ran.exited);

    let longest = "x".repeat((63 << 10) - "trap - EXIT\nexec -- 'printf' '%s' ''".len());
    let ran = host.run(request(&["printf", "%s", &longest])?, b"")?;
    assert!(ran.stdout == longest.as_bytes(), "{:?}", ran.exited);
    let too_long = WorkerMessage::Run(request(&["printf", "%s", &format!("{longest}x")])?);
    assert_eq!(host.refused(too_long, vec![])?, ErrorCode::CommandTooLong);
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn nothing_of_one_command_shows_in_the_next() -> TestResult {
    let folders = Folders::new()?;
    let mut host = folders.start("state", &[])?;
    for (name, value) in [("SECRET", "it's $HOME"), ("__wcs_c", "echo replaced")] {
        let with_env = RunRequest {
            env: env_of(name, value)?,
            cwd: Some(path("/tmp")?),
            ..request(&["printenv", name])?
        };
        assert_eq!(host.run(with_env, b"")?.stdout, format!("{value}\n").as_bytes());
    }
    let not_found = RunRequest {
        env: env_of("SECRET", "at rest")?,
        ..request(&["no-such-program"])?
    };
    host.run(not_found, b"")?;
    assert_eq!(host.sh("ls -A /run/wasmkernel-sandbox")?, "");
    host.run(request(&["sh", "-c", "cd /tmp; umask 000; export LEFT=1"])?, b"")?;
    let ran = host.run(request(&["sh", "-c", "pwd; umask; env"])?, b"")?;
    let seen = String::from_utf8(ran.stdout)?;
    assert!(seen.starts_with("/home/user\n0022\n"), "{seen}");
    for leaked in ["SECRET", "__wcs", "LEFT"] {
        assert!(!seen.contains(leaked), "{seen}");
    }
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn the_ways_a_command_ends_are_told_apart() -> TestResult {
    let folders = Folders::new()?;
    let mut host = folders.start("state", &[])?;
    let mut exit = |request| -> TestResult<Exit> { Ok(host.run(request, b"")?.exited.exit) };
    assert_eq!(exit(request(&["sh", "-c", "exit 3"])?)?, Exit::Status(3));
    assert_eq!(exit(request(&["no-such-program"])?)?, Exit::Status(127));
    assert_eq!(exit(request(&["sh", "-c", "kill -SEGV $$"])?)?, Exit::Signal(11));
    let slow = RunRequest {
        time_limit_ms: limit(Duration::from_millis(300))?,
        ..request(&["sleep", "30"])?
    };
    let began = Instant::now();
    assert_eq!(exit(slow)?, Exit::TimedOut);
    assert!(began.elapsed() < Duration::from_secs(10));
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn a_run_ends_with_its_program_and_not_with_a_background_process() -> TestResult {
    let folders = Folders::new()?;
    let mut host = folders.start("state", &[])?;
    let began = Instant::now();
    let ran = host.run(root_sh("sleep 1234 & echo hi")?, b"")?;
    assert_eq!(
        (ran.exited.exit, ran.stdout.as_slice()),
        (Exit::Status(0), b"hi\n".as_slice())
    );
    assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
    assert_eq!(host.sh("ps -o args | grep -c '[s]leep 1234'")?, "1\n");
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn a_time_limit_may_be_long_but_not_over_the_operators() -> TestResult {
    let folders = Folders::new()?;
    let with_limit = |seconds| -> TestResult<RunRequest> {
        Ok(RunRequest {
            time_limit_ms: limit(Duration::from_secs(seconds))?,
            ..request(&["true"])?
        })
    };
    let mut host = folders.start("default", &[])?;
    assert_eq!(host.run(with_limit(3600)?, b"")?.exited.exit, Exit::Status(0));
    let mut host = folders.start("short", &["--max-time-limit-seconds", "5"])?;
    assert_eq!(host.run(with_limit(5)?, b"")?.exited.exit, Exit::Status(0));
    let over = WorkerMessage::Run(with_limit(6)?);
    assert_eq!(host.refused(over, vec![])?, ErrorCode::LimitReached);
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn commands_run_at_once_and_one_can_be_killed() -> TestResult {
    let folders = Folders::new()?;
    let mut host = folders.start("state", &["--max-running-per-sandbox", "2"])?;
    let pid = host.begin(root_sh("echo up; sleep 1234; echo never")?)?;
    let (up, bytes) = host.next()?;
    let stream = OutputStream::Stdout;
    assert_eq!((up, bytes), (HostMessage::Output { id: RUN, stream }, b"up\n".to_vec()));

    let second = RunRequest {
        id: OTHER,
        ..root_sh("echo second")?
    };
    let ran = host.run(second.clone(), b"")?;
    assert_eq!((ran.exited.exit, ran.stdout), (Exit::Status(0), b"second\n".to_vec()));

    let group = RunRequest {
        id: OTHER,
        ..root_sh(&format!("kill -0 -{pid} && echo there"))?
    };
    assert_eq!(host.run(group, b"")?.stdout, b"there\n");

    let again = WorkerMessage::Run(request(&["true"])?);
    assert_eq!(host.refused(again, vec![])?, ErrorCode::DuplicateId);
    assert_eq!(
        host.refused(WorkerMessage::Save { id: OTHER }, vec![])?,
        ErrorCode::Busy
    );

    // An id without a run is nobody's.
    host.send(WorkerMessage::Kill { id: OTHER })?;
    host.send(WorkerMessage::Kill { id: RUN })?;
    let exited = Exited {
        id: RUN,
        exit: Exit::Interrupted,
        stdout_truncated: OutputTruncation::Complete,
        stderr_truncated: OutputTruncation::Complete,
    };
    assert_eq!(host.next()?.0, HostMessage::Exited(exited));
    assert_eq!(host.sh("ps -o args | grep -c '[s]leep 1234'")?, "0\n");

    for id in [RUN, OTHER] {
        let sleep = RunRequest {
            id,
            ..request(&["sleep", "30"])?
        };
        host.begin(sleep)?;
    }
    let third = RunRequest {
        id: RequestId::new(3),
        ..second
    };
    assert_eq!(
        host.refused(WorkerMessage::Run(third), vec![])?,
        ErrorCode::LimitReached
    );
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn each_stream_is_cut_at_the_limit_and_says_so() -> TestResult {
    let folders = Folders::new()?;
    let mut host = folders.start("state", &["--max-output-bytes", "200000"])?;
    let script = "head -c 5000000 /dev/zero; echo fine >&2";
    let whole = host.run(root_sh(script)?, b"")?;
    assert_eq!(
        (whole.stdout.len(), whole.stderr.as_slice()),
        (200_000, b"fine\n".as_slice())
    );
    let cut = |ran: &Ran| (ran.exited.stdout_truncated, ran.exited.stderr_truncated);
    assert_eq!(cut(&whole), (OutputTruncation::Truncated, OutputTruncation::Complete));
    assert_eq!(whole.exited.exit, Exit::Status(0));

    let with_limit = |bytes| -> TestResult<RunRequest> {
        Ok(RunRequest {
            max_output_bytes: Some(OutputLimit::new(bytes)),
            ..root_sh("printf 12345; printf 123 >&2")?
        })
    };
    let ran = host.run(with_limit(3)?, b"")?;
    assert_eq!(
        (ran.stdout.as_slice(), ran.stderr.as_slice()),
        (b"123".as_slice(), b"123".as_slice())
    );
    assert_eq!(cut(&ran), (OutputTruncation::Truncated, OutputTruncation::Complete));
    let over = WorkerMessage::Run(with_limit(200_001)?);
    assert_eq!(host.refused(over, vec![])?, ErrorCode::LimitReached);
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn files_go_in_and_out_as_bytes() -> TestResult {
    let folders = Folders::new()?;
    let mut host = folders.start("state", &["--max-file-bytes", "1000000"])?;
    let (id, user, root) = (RUN, Who::User, Who::Root);
    let data: Vec<u8> = (0..=255).cycle().take(1_000_000).collect();
    for name in ["/tmp/a b'$x", "-", "empty"] {
        let data = if name == "empty" { Vec::new() } else { data.clone() };
        let write = WorkerMessage::WriteFile {
            id,
            path: path(name)?,
            who: user,
        };
        host.send_with(write, data.clone())?;
        assert_eq!(host.next()?.0, HostMessage::Written { id });
        host.send(WorkerMessage::ReadFile {
            id,
            path: path(name)?,
            who: user,
        })?;
        let (message, read) = host.next()?;
        assert!(
            message == HostMessage::File { id } && read == data,
            "{name}: {message:?}"
        );
    }
    assert_eq!(host.sh("stat -c '%U %a' /home/user/-")?, "user 644\n");

    let write = |name| -> TestResult<WorkerMessage> {
        Ok(WorkerMessage::WriteFile {
            id,
            path: path(name)?,
            who: user,
        })
    };
    let read = |name, who| -> TestResult<WorkerMessage> {
        Ok(WorkerMessage::ReadFile {
            id,
            path: path(name)?,
            who,
        })
    };
    assert_eq!(
        host.refused(write("/etc/passwd")?, b"x".to_vec())?,
        ErrorCode::FileError
    );
    assert_eq!(
        host.refused(write("no/such/folder")?, b"x".to_vec())?,
        ErrorCode::FileError
    );
    assert_eq!(
        host.refused(write("big")?, vec![0; 1_000_001])?,
        ErrorCode::FileTooLarge
    );
    assert_eq!(host.refused(read("missing", user)?, vec![])?, ErrorCode::FileError);
    assert_eq!(host.refused(read("/etc/shadow", user)?, vec![])?, ErrorCode::FileError);
    host.sh("head -c 1000001 /dev/zero > /tmp/big")?;
    assert_eq!(host.refused(read("/tmp/big", root)?, vec![])?, ErrorCode::FileTooLarge);
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn a_save_starts_in_another_process_while_the_source_runs_on() -> TestResult {
    let folders = Folders::new()?;
    let mut source = folders.start("source", &[])?;
    source.sh("echo saved > /root/note; sleep 4321 > /dev/null 2>&1 &")?;
    let (file, sha256) = source.save()?;
    source.sh("echo source > /root/note")?;

    let restore = ["--restore", text(&file)?, "--restore-sha256", sha256.as_str()];
    let mut first = folders.spawn("first", &restore)?;
    let ready = first.next()?.0;
    assert!(
        matches!(
            ready,
            HostMessage::Ready {
                opened: Opened::Restored,
                ..
            }
        ),
        "{ready:?}"
    );
    let mut second = folders.start("second", &restore)?;
    assert_eq!(first.sh("cat /root/note; echo first > /root/note")?, "saved\n");
    assert_eq!(second.sh("cat /root/note")?, "saved\n");
    assert_eq!(first.sh("ps -o args | grep -c '[s]leep 4321'")?, "1\n");
    let random = "head -c 16 /dev/urandom | od -An -tx1";
    assert_ne!(first.sh(random)?, second.sh(random)?);
    assert_eq!(source.sh("cat /root/note")?, "source\n");

    let (again, _) = source.save()?;
    assert_ne!(again, file);
    source.retire(Duration::from_secs(5))?;
    assert_eq!(second.sh("echo alive")?, "alive\n");
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn saves_at_once_each_keep_a_file_of_their_own() -> TestResult {
    let folders = Folders::new()?;
    let mut host = folders.start("state", &[])?;
    for id in 1..=6 {
        host.send(WorkerMessage::Save { id: RequestId::new(id) })?;
    }
    let mut files = BTreeSet::new();
    for _ in 1..=6 {
        let (file, sha256) = match host.next()?.0 {
            HostMessage::Saved { file, sha256, .. } => (file, sha256),
            other => return Err(format!("not saved: {other:?}").into()),
        };
        assert_eq!(Digest::from_sha256(Sha256::digest(fs::read(&file)?).into()), sha256);
        files.insert(file);
    }
    assert_eq!(files.len(), 6);
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn a_save_that_does_not_fit_is_not_restored() -> TestResult {
    let folders = Folders::new()?;
    let (file, sha256) = folders.start("source", &[])?.save()?;
    let (file, sha256) = (text(&file)?, sha256.as_str());
    for (state, restore) in [
        ("digest", vec!["--restore", file, "--restore-sha256", OTHER_DIGEST]),
        (
            "cpus",
            vec!["--restore", file, "--restore-sha256", sha256, "--cpus", "1"],
        ),
        (
            "memory",
            vec!["--restore", file, "--restore-sha256", sha256, "--memory-mib", "256"],
        ),
    ] {
        let failed = folders.spawn(state, &restore)?.next()?.0;
        assert!(
            matches!(
                failed,
                HostMessage::Error {
                    id: None,
                    code: ErrorCode::RestoreFailed,
                    ..
                }
            ),
            "{state}: {failed:?}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn hosts_that_start_at_once_share_one_prepared_base() -> TestResult {
    let folders = Folders::new()?;
    let prepare = ["--prepare", "head -c 16 /dev/urandom | od -An -tx1 > /etc/prepared"];
    let mut racing = [
        folders.spawn("a", &prepare)?,
        folders.spawn("b", &prepare)?,
        folders.spawn("c", &prepare)?,
    ];
    for host in &mut racing {
        let ready = host.next()?.0;
        assert!(matches!(ready, HostMessage::Ready { .. }), "{ready:?}");
        assert_eq!(host.sh("wc -l < /etc/prepared")?, "1\n");
    }
    let prepared = folders.start("d", &prepare)?.sh("cat /etc/prepared")?;
    assert_eq!(folders.start("e", &prepare)?.sh("cat /etc/prepared")?, prepared);
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn the_end_of_stdin_ends_the_host_whatever_it_does() -> TestResult {
    let folders = Folders::new()?;
    let mut busy = folders.start("busy", &[])?;
    // Output nobody reads fills the pipe, so the host is also stuck in a write.
    busy.send(WorkerMessage::Run(root_sh("cat /dev/zero")?))?;
    thread::sleep(Duration::from_millis(500));
    let (status, _) = busy.retire(Duration::from_secs(5))?;
    assert!(status.success(), "{status}");

    let preparing = folders.spawn("preparing", &["--prepare", "sleep 600"])?;
    thread::sleep(Duration::from_secs(1));
    let (status, _) = preparing.retire(Duration::from_secs(5))?;
    assert!(status.success(), "{status}");
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn the_guest_does_not_reach_this_machine() -> TestResult {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let port = listener.local_addr()?.port();
    // Connecting a UDP socket sends nothing; it only tells which address of this machine faces outward.
    let outward = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let own = match outward.connect((Ipv4Addr::new(192, 0, 2, 1), 9)) {
        Ok(()) => outward.local_addr()?.ip().to_string(),
        Err(_) => "127.0.0.1".into(),
    };
    TcpStream::connect((own.as_str(), port))?;
    listener.accept()?;
    listener.set_nonblocking(true)?;
    let folders = Folders::new()?;
    let mut host = folders.start("state", &[])?;
    for address in ["127.0.0.1", "10.0.2.2", &own] {
        let reached = host.sh(&format!("echo hi | nc -w 3 {address} {port} && echo reached"))?;
        assert_eq!(reached, "", "{address}");
    }
    assert!(listener.accept().is_err(), "the guest reached this machine");
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn the_host_keeps_no_inherited_variable_and_logs_no_secret() -> TestResult {
    let folders = Folders::new()?;
    let mut command = host();
    command
        .args(folders.args()?)
        .arg("--state-dir")
        .arg(folders.root.path().join("state"))
        .env("WORKER_TOKEN", "inherited-secret");
    let mut host = Host::spawn(command)?.ready()?;
    let shown = Command::new("ps")
        .args(["eww", "-p", &host.pid().to_string()])
        .output()?;
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(
        shown.contains("--kernels") && !shown.contains("inherited-secret"),
        "{shown}"
    );

    let with_env = RunRequest {
        env: env_of("TOKEN", "env-secret")?,
        ..root_sh("echo command-secret; echo console-secret > /dev/console")?
    };
    host.run(with_env, b"stdin-secret")?;
    let id = RUN;
    let write = WorkerMessage::WriteFile {
        id,
        path: path("f")?,
        who: Who::User,
    };
    host.send_with(write, b"file-secret".to_vec())?;
    assert_eq!(host.next()?.0, HostMessage::Written { id });
    let missing = WorkerMessage::ReadFile {
        id,
        path: path("name-secret")?,
        who: Who::User,
    };
    assert_eq!(host.refused(missing, vec![])?, ErrorCode::FileError);

    // A guest that shuts down ends the host.
    host.send(WorkerMessage::Run(root_sh("poweroff -f")?))?;
    let ended = loop {
        if let (HostMessage::Error { id: None, code, .. }, _) = host.next()? {
            break code;
        }
    };
    assert_eq!(ended, ErrorCode::SandboxEnded);
    let (status, logs) = host.retire(Duration::from_secs(5))?;
    assert!(!status.success());
    assert!(
        logs.contains("the sandbox runs") && logs.contains("the sandbox ended"),
        "{logs}"
    );
    assert!(!logs.contains("secret"), "{logs}");
    Ok(())
}

#[test]
#[ignore = "needs a wasmkernel kernel set: set WASMKERNEL_TEST_SET to its folder and run with --ignored"]
fn the_doctor_runs_a_guest_and_reports_it() -> TestResult {
    let folders = Folders::new()?;
    let output = host()
        .arg("--doctor")
        .args(folders.args()?)
        .args(["--cpus", "1"])
        .output()?;
    std::io::stderr().write_all(&output.stderr)?;
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert!(output.status.success(), "{report}");
    assert_eq!(
        (&report["available"], &report["cpus"], &report["egress"]),
        (&true.into(), &1.into(), &"none".into())
    );
    Ok(())
}
