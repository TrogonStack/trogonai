use futures_executor::block_on;
use futures_util::StreamExt;

use std::sync::mpsc::channel;

use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::*;
use crate::test_liveness::{describe, ended_or_awaiting_another_reaper};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn reap_keeps_final_diagnostics_when_the_stderr_reader_is_scheduled_after_exit() {
    let (release, reader_gate) = channel();
    STDERR_READER_GATE.set(Some(reader_gate));
    let Attached { mut process, .. } =
        block_on(NativeProcessAttach.attach(shell("printf 'final diagnostic\\n' >&2; exit 3")))
            .expect("sh is on the machine");
    let (finished, observed) = channel();
    let worker = thread::spawn(move || {
        let exit = block_on(process.reap());
        let _ = finished.send((exit, process.diagnostics()));
    });
    let early = observed.recv_timeout(std::time::Duration::from_millis(100));
    release.send(()).expect("the stderr reader is waiting");
    let completed = match early {
        Ok(completed) => completed,
        Err(RecvTimeoutError::Timeout) => observed
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("reaping completes after the reader is released"),
        Err(error) => panic!("the lifecycle worker disappeared: {error}"),
    };
    worker.join().expect("the caller completes");
    assert_eq!(completed.0, Some(ExitStatus::Code(3)));
    assert_eq!(completed.1.stderr.head(), b"final diagnostic\n");
}

#[test]
fn stdout_eof_keeps_the_final_startup_diagnostic() {
    let (release, reader_gate) = channel();
    STDERR_READER_GATE.set(Some(reader_gate));
    let Attached { process, mut output } =
        block_on(NativeProcessAttach.attach(shell("printf 'startup failure\\n' >&2; exit 3")))
            .expect("sh is on the machine");
    let (finished, observed) = channel();
    let worker = thread::spawn(move || {
        assert!(block_on(output.next()).is_none());
        let _ = finished.send(process.diagnostics());
    });
    let early = observed.recv_timeout(std::time::Duration::from_millis(100));
    release.send(()).expect("the stderr reader is waiting");
    let diagnostics = match early {
        Ok(diagnostics) => diagnostics,
        Err(RecvTimeoutError::Timeout) => observed
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("EOF arrives after the reader is released"),
        Err(error) => panic!("the output worker disappeared: {error}"),
    };
    worker.join().expect("the caller completes");
    assert_eq!(diagnostics.stderr.head(), b"startup failure\n");
}

#[test]
fn a_server_answers_on_the_pipe_it_was_written_to() {
    let attached = block_on(NativeProcessAttach.attach(Command::new("cat"))).expect("cat is on the machine");
    let Attached {
        mut process,
        mut output,
    } = attached;

    block_on(process.write(b"hello\n")).expect("the pipe takes the bytes");
    let chunk = block_on(output.next())
        .expect("the server answers")
        .expect("the read succeeds");

    assert_eq!(chunk.as_ref(), b"hello\n");

    block_on(process.close_input());
    assert!(block_on(output.next()).is_none());
    assert_eq!(block_on(process.reap()), Some(ExitStatus::Code(0)));
}

#[test]
fn a_server_that_floods_an_unpolled_stream_is_held_back() {
    let marker = std::env::temp_dir().join(format!("trogonai-flood-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let script = format!(
        "head -c 67108864 /dev/zero; touch {}",
        marker.to_str().expect("a temp path is text")
    );
    let Attached {
        mut process,
        mut output,
    } = block_on(NativeProcessAttach.attach(shell(&script))).expect("sh is on the machine");

    std::thread::sleep(std::time::Duration::from_millis(500));
    let finished_unread = marker.exists();

    let mut total = 0_usize;
    while let Some(chunk) = block_on(output.next()) {
        total += chunk.expect("the read succeeds").len();
    }
    assert!(block_on(process.reap()).is_some());
    let _ = std::fs::remove_file(&marker);

    assert!(
        !finished_unread,
        "the server wrote everything into memory nobody was reading"
    );
    assert_eq!(total, 67_108_864);
}

#[test]
fn a_write_to_a_server_that_never_reads_can_be_given_up_on() {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Attached { mut process, .. } =
            block_on(NativeProcessAttach.attach(shell("sleep 30"))).expect("sh is on the machine");
        let payload = vec![b'x'; 4 * 1024 * 1024];
        let write = Box::pin(process.write(&payload));
        let (wake, woken) = futures_channel::oneshot::channel::<()>();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let _ = wake.send(());
        });
        let gave_up = matches!(
            block_on(futures_util::future::select(write, woken)),
            futures_util::future::Either::Right(_)
        );
        let _ = sender.send(gave_up);
        block_on(process.terminate());
    });

    let gave_up = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the caller gets control back while the server is not reading");
    assert!(gave_up);
}

const ORPHAN_HOST: &str = "TROGONAI_AGENT_TEST_ORPHAN_HOST_PIDFILE";

#[test]
fn orphan_host_that_attaches_a_server_and_waits() {
    if let Some(pidfile) = SystemEnv.var_os(ORPHAN_HOST) {
        attach_a_stubborn_server_and_wait(&pidfile);
    }
}

#[test]
fn orphan_host_that_is_held_before_it_confirms_its_server() {
    if let Some(pidfile) = SystemEnv.var_os(ORPHAN_HOST) {
        crate::exit_reaper::BEFORE_CONFIRMING.set(Some(Box::new(wait_to_be_killed)));
        attach_a_stubborn_server_and_wait(&pidfile);
    }
}

/// Ends by itself only if the test that was to kill this process is gone.
fn wait_to_be_killed() {
    let _ = std::io::stdin().read(&mut [0_u8; 1]);
    std::process::exit(0);
}

fn attach_a_stubborn_server_and_wait(pidfile: &std::ffi::OsStr) {
    let script = format!(
        "trap '' TERM; echo $$ > {}; while :; do sleep 1; done",
        pidfile.to_str().expect("a temp path is text")
    );
    let Attached { process, .. } = block_on(NativeProcessAttach.attach(shell(&script))).expect("sh is on the machine");
    std::mem::forget(process);
    wait_to_be_killed();
}

#[test]
fn a_server_does_not_outlive_a_host_that_is_killed() {
    assert_a_killed_host_leaves_no_server("orphan_host_that_attaches_a_server_and_waits");
}

#[test]
fn a_server_does_not_outlive_a_host_killed_before_it_confirms_the_server() {
    assert_a_killed_host_leaves_no_server("orphan_host_that_is_held_before_it_confirms_its_server");
}

fn assert_a_killed_host_leaves_no_server(host_test: &str) {
    let scratch = tempfile::tempdir().expect("a scratch directory");
    let pidfile = scratch.path().join("server.pid");
    let mut host = std::process::Command::new(std::env::current_exe().expect("a test binary"))
        .args([
            "--exact",
            &format!("attached_process::tests::{host_test}"),
            "--nocapture",
        ])
        .env(ORPHAN_HOST, &pidfile)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the test binary starts");

    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    let server = loop {
        if let Some(pid) = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "the host never started a server");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    host.kill().expect("the host is killed");
    let _ = host.wait();

    let deadline = Instant::now() + std::time::Duration::from_secs(8);
    while !ended_or_awaiting_another_reaper(server) && Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let survivor = (!ended_or_awaiting_another_reaper(server)).then(|| describe(server));
    if survivor.is_some()
        && let Some(pid) = rustix::process::Pid::from_raw(server)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }

    assert_eq!(survivor, None, "the server outlived the host that started it");
}

#[test]
fn a_server_that_is_not_there_is_named_in_the_refusal() {
    let failure = match block_on(NativeProcessAttach.attach(Command::new("trogonai-no-such-server"))) {
        Ok(_) => panic!("nothing by that name is on the machine"),
        Err(failure) => failure,
    };

    assert!(matches!(failure, ProcessError::NotFound(name) if name == "trogonai-no-such-server"));
}

#[test]
fn a_server_that_is_told_to_end_is_ended() {
    let attached = block_on(NativeProcessAttach.attach(Command::new("cat"))).expect("cat is on the machine");
    let Attached { mut process, .. } = attached;

    block_on(process.terminate());

    assert!(block_on(process.reap()).is_some());
}

fn shell(script: &str) -> Command {
    Command::new("sh").arg("-c").arg(script)
}

fn drained_diagnostics(process: &dyn AttachedProcess, drained: impl Fn(&ChildDiagnostics) -> bool) -> ChildDiagnostics {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let diagnostics = process.diagnostics();
        if drained(&diagnostics) || std::time::Instant::now() >= deadline {
            return diagnostics;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_child_that_exits_leaves_its_stderr_and_exit_status_behind() {
    let attached = block_on(NativeProcessAttach.attach(shell("echo boom >&2; exit 3"))).expect("sh is on the machine");
    let Attached { mut process, .. } = attached;

    assert_eq!(block_on(process.reap()), Some(ExitStatus::Code(3)));
    let diagnostics = drained_diagnostics(process.as_ref(), |diagnostics| diagnostics.stderr.head() == b"boom\n");
    assert_eq!(diagnostics.exit, Some(ExitStatus::Code(3)));
    assert_eq!(diagnostics.stderr.head(), b"boom\n");
}

#[test]
fn a_chatty_stderr_does_not_stall_the_child_from_exiting() {
    let attached = block_on(NativeProcessAttach.attach(shell(
        "i=0; while [ $i -lt 20000 ]; do echo 'a noisy line of diagnostics'; i=$((i+1)); done >&2",
    )))
    .expect("sh is on the machine");
    let Attached { mut process, .. } = attached;

    assert!(block_on(process.reap()).is_some());
    let diagnostics = drained_diagnostics(process.as_ref(), |diagnostics| {
        diagnostics.stderr.omitted() && !diagnostics.stderr.tail().is_empty()
    });
    assert!(diagnostics.stderr.omitted());
    assert!(!diagnostics.stderr.head().is_empty());
    assert!(!diagnostics.stderr.tail().is_empty());
}

#[test]
fn a_detached_descendant_holding_stderr_open_does_not_block_reaping() {
    let attached = block_on(NativeProcessAttach.attach(shell("sh -c 'sleep 5' >&2 & disown; exit 0")))
        .expect("sh is on the machine");
    let Attached { mut process, .. } = attached;

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(block_on(process.reap()));
    });
    let outcome = receiver
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("the parent's own exit is not held hostage by a descendant's pipe");
    assert_eq!(outcome, Some(ExitStatus::Code(0)));
}

#[test]
fn stderr_drain_threads_exit_once_their_pipe_closes_and_do_not_accumulate_across_restarts() {
    let active = Arc::new(AtomicUsize::new(0));
    for _ in 0..20 {
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("echo boom >&2; exit 0")
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh is on the machine");
        let stderr = child.stderr.take().expect("stderr was piped");
        let diagnostics = Arc::new(Mutex::new(ChildDiagnostics {
            stderr: StderrCapture::new(STDERR_HEAD_CAPACITY, STDERR_TAIL_CAPACITY),
            exit: None,
        }));
        let drained = Arc::clone(&diagnostics);
        let counted = Arc::clone(&active);
        counted.fetch_add(1, Ordering::SeqCst);
        let handle = thread::spawn(move || {
            drain_stderr(stderr, &drained);
            counted.fetch_sub(1, Ordering::SeqCst);
        });

        let _ = child.wait();
        handle.join().expect("a drain thread does not panic draining its pipe");

        assert_eq!(
            active.load(Ordering::SeqCst),
            0,
            "a restart's drain thread exits once its pipe closes, rather than piling up \
             across the next one"
        );
    }
}
