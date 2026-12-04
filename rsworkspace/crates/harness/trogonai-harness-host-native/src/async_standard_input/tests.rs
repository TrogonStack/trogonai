use trogon_std::env::{ReadEnv as _, SystemEnv};

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use std::os::fd::AsFd;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::Errno;
use trogonai_harness_host::standard_input::StandardInput;

use super::{BACKLOG_CAPACITY, NativeAsyncStandardInput};

const PIPE_CHILD: &str = "TROGONAI_AGENT_ASYNC_STANDARD_INPUT_PIPE_CHILD";
const READY: &str = "async-stdin-pipe-ready";
const PENDING: &str = "async-stdin-read-pending";

#[test]
fn an_open_pipe_yields_then_preserves_partial_reads_cancellation_and_eof() {
    if SystemEnv.var_os(PIPE_CHILD).is_some() {
        eprintln!("{READY}");
        let mut input = NativeAsyncStandardInput::new().expect("the async stdin worker starts");
        let mut buffer = [0; 3];
        let mut read = input.read(&mut buffer);
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(read.as_mut().poll(&mut context), Poll::Pending));
        eprintln!("{PENDING}");
        drop(read);
        let first = futures_executor::block_on(input.read(&mut buffer)).expect("input arrives");
        assert_eq!(&buffer[..first], b"abc");
        let mut second = [0; 2];
        let read = futures_executor::block_on(input.read(&mut second)).expect("the next bytes");
        assert_eq!(&second[..read], b"de");
        let mut rest = [0; 8];
        let read = futures_executor::block_on(input.read(&mut rest)).expect("the remaining bytes");
        assert_eq!(&rest[..read], b"fgh");
        assert_eq!(futures_executor::block_on(input.read(&mut rest)), Ok(0));
        assert_eq!(futures_executor::block_on(input.read(&mut rest)), Ok(0));
        assert_eq!(futures_executor::block_on(input.read(&mut [])), Ok(0));
        return;
    }

    run_in_pipe(
        "async_standard_input::tests::an_open_pipe_yields_then_preserves_partial_reads_cancellation_and_eof",
        Some(b"abcdefgh"),
    );
}

#[test]
fn dropping_an_idle_reader_joins_its_worker_without_closing_process_stdin() {
    if SystemEnv.var_os(PIPE_CHILD).is_some() {
        eprintln!("{READY}");
        let mut input = NativeAsyncStandardInput::new().expect("the async stdin worker starts");
        let mut buffer = [0; 1];
        let mut read = input.read(&mut buffer);
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(read.as_mut().poll(&mut context), Poll::Pending));
        drop(read);
        eprintln!("{PENDING}");
        drop(input);
        rustix::io::fcntl_getfd(std::io::stdin()).expect("process stdin remains open");
        return;
    }
    run_in_pipe(
        "async_standard_input::tests::dropping_an_idle_reader_joins_its_worker_without_closing_process_stdin",
        None,
    );
}

#[test]
fn an_unconsumed_reader_applies_backpressure_and_preserves_its_bounded_backlog() {
    if SystemEnv.var_os(PIPE_CHILD).is_some() {
        eprintln!("{READY}");
        let (reader, writer) = rustix::pipe::pipe().expect("a real pipe opens");
        let flags = rustix::fs::fcntl_getfl(&writer).expect("the pipe's flags are readable");
        rustix::fs::fcntl_setfl(&writer, flags | rustix::fs::OFlags::NONBLOCK)
            .expect("the producer can observe backpressure without blocking");
        let payload = [b'x'; 4096];
        let mut pipe_capacity = 0;
        loop {
            match rustix::io::write(&writer, &payload) {
                Ok(count) => pipe_capacity += count,
                Err(rustix::io::Errno::WOULDBLOCK) => break,
                Err(error) => panic!("the initial pipe capacity is observable: {error}"),
            }
        }
        let mut left = pipe_capacity;
        let mut bytes = [0; 4096];
        while left != 0 {
            let count = rustix::io::read(&reader, &mut bytes).expect("the initial pipe contents can be drained");
            assert_ne!(count, 0);
            left -= count;
        }
        let mut input = NativeAsyncStandardInput::from_fd(reader).expect("the async reader owns the real pipe");
        let mut read = input.read(&mut bytes);
        let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(matches!(read.as_mut().poll(&mut context), Poll::Pending));
        drop(read);
        eprintln!("{PENDING}");
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut accepted = 0;
        while Instant::now() < deadline {
            match rustix::io::write(&writer, &payload) {
                Ok(count) => accepted += count,
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("the bounded producer can write: {error}"),
            }
            assert!(
                accepted <= pipe_capacity + BACKLOG_CAPACITY,
                "the host consumed more than its bounded backlog before the caller read"
            );
        }
        assert!(
            accepted >= BACKLOG_CAPACITY,
            "the worker did not consume enough to exercise its backlog bound"
        );
        drop(writer);
        let mut received = 0;
        loop {
            let count = futures_executor::block_on(input.read(&mut bytes)).expect("all admitted bytes can be read");
            if count == 0 {
                break;
            }
            assert!(bytes[..count].iter().all(|byte| *byte == b'x'));
            received += count;
        }
        assert_eq!(received, accepted);
        assert_eq!(futures_executor::block_on(input.read(&mut bytes)), Ok(0));
        return;
    }
    run_in_pipe(
        "async_standard_input::tests::an_unconsumed_reader_applies_backpressure_and_preserves_its_bounded_backlog",
        None,
    );
}

#[test]
fn a_native_read_error_settles_again_without_hanging() {
    if SystemEnv.var_os(PIPE_CHILD).is_some() {
        eprintln!("{READY}");
        let directory = std::fs::File::open(".").expect("the test directory exists");
        let mut input =
            NativeAsyncStandardInput::from_fd(directory.into()).expect("the worker can take an owned descriptor");
        eprintln!("{PENDING}");
        let mut buffer = [0; 1];
        let first = futures_executor::block_on(input.read(&mut buffer));
        assert!(matches!(
            first,
            Err(trogonai_harness_host::standard_input::StandardInputError::Failed(_))
        ));
        assert_eq!(futures_executor::block_on(input.read(&mut buffer)), first);
        return;
    }
    run_in_pipe(
        "async_standard_input::tests::a_native_read_error_settles_again_without_hanging",
        None,
    );
}

#[test]
fn dropping_a_reader_with_a_full_backlog_joins_its_worker() {
    if SystemEnv.var_os(PIPE_CHILD).is_some() {
        eprintln!("{READY}");
        let (reader, writer) = rustix::pipe::pipe().expect("a real pipe opens");
        let flags = rustix::fs::fcntl_getfl(&writer).expect("the pipe's flags are readable");
        rustix::fs::fcntl_setfl(&writer, flags | rustix::fs::OFlags::NONBLOCK)
            .expect("the producer can observe backpressure without blocking");
        let input = NativeAsyncStandardInput::from_fd(reader).expect("the async reader owns the real pipe");
        eprintln!("{PENDING}");
        let payload = [b'x'; 4096];
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut accepted = 0;
        let mut stalled_since = None;
        while Instant::now() < deadline {
            match rustix::io::write(&writer, &payload) {
                Ok(count) => {
                    accepted += count;
                    stalled_since = None;
                }
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    let stalled_since = stalled_since.get_or_insert_with(Instant::now);
                    if stalled_since.elapsed() >= Duration::from_millis(50) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("the bounded producer can write: {error}"),
            }
        }
        assert!(accepted >= BACKLOG_CAPACITY);
        assert!(stalled_since.is_some_and(|since| since.elapsed() >= Duration::from_millis(50)));
        drop(input);
        drop(writer);
        return;
    }
    run_in_pipe(
        "async_standard_input::tests::dropping_a_reader_with_a_full_backlog_joins_its_worker",
        None,
    );
}

#[test]
fn a_pipe_child_that_fills_stdout_still_finishes_inside_the_helper_deadline() {
    if SystemEnv.var_os(PIPE_CHILD).is_some() {
        eprintln!("{READY}");
        eprintln!("{PENDING}");
        let _ = std::io::stderr().flush();
        let chunk = [b'z'; 4096];
        let mut left = 256 * 1024;
        let mut stdout = std::io::stdout();
        while left != 0 {
            let count = chunk.len().min(left);
            stdout
                .write_all(&chunk[..count])
                .expect("the parent drains stdout while the deadline is open");
            left -= count;
        }
        stdout.flush().expect("the filled stdout reaches the parent");
        return;
    }
    run_in_pipe(
        "async_standard_input::tests::a_pipe_child_that_fills_stdout_still_finishes_inside_the_helper_deadline",
        None,
    );
}

fn run_in_pipe(test_name: &str, input: Option<&[u8]>) {
    let mut child = OwnedChild(Some(
        Command::new(std::env::current_exe().expect("the test executable has a path"))
            .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
            .env(PIPE_CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the exact public-API test starts"),
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut diagnostics = Vec::new();
    let mut captured_stdout = Vec::new();
    let mut input_left = input.map(<[u8]>::to_vec);
    let mut stdout_eof = false;
    let mut stderr_eof = false;
    {
        let process = child.0.as_mut().expect("the child remains owned");
        set_nonblocking(process.stdin.as_ref().expect("stdin is piped"));
        set_nonblocking(process.stdout.as_ref().expect("stdout is piped"));
        set_nonblocking(process.stderr.as_ref().expect("stderr is piped"));
    }
    let mut status = None;
    while Instant::now() < deadline {
        let process = child.0.as_mut().expect("the child remains owned");
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 10_000_000,
        };
        let deliver = diagnostics_contain(&diagnostics, PENDING) && input_left.is_some();
        if deliver {
            let stdin = process.stdin.as_ref().expect("stdin stays owned until delivered");
            let stdout = process.stdout.as_ref().expect("stdout is piped");
            let stderr = process.stderr.as_ref().expect("stderr is piped");
            let mut descriptors = [
                PollFd::new(stdout, PollFlags::IN),
                PollFd::new(stderr, PollFlags::IN),
                PollFd::new(stdin, PollFlags::OUT),
            ];
            poll(&mut descriptors, Some(&timeout)).expect("the child pipes can be polled");
            if descriptors[0]
                .revents()
                .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
            {
                stdout_eof = drain_pipe(stdout, &mut captured_stdout, deadline) || stdout_eof;
            }
            if descriptors[1]
                .revents()
                .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
            {
                stderr_eof = drain_pipe(stderr, &mut diagnostics, deadline) || stderr_eof;
            }
            if descriptors[2].revents().intersects(PollFlags::OUT) {
                let written = {
                    let bytes = input_left.as_deref().expect("input remains");
                    rustix::io::write(stdin, bytes)
                };
                match written {
                    Ok(0) => {
                        panic!("the child input pipe closed before the payload was written")
                    }
                    Ok(count) => {
                        let rest = input_left.as_deref().expect("input remains")[count..].to_vec();
                        if rest.is_empty() {
                            input_left = None;
                        } else {
                            input_left = Some(rest);
                        }
                    }
                    Err(Errno::INTR | Errno::WOULDBLOCK) => {}
                    Err(error) => panic!("input can be delivered after yielding: {error}"),
                }
            }
            if input_left.is_none() {
                drop(process.stdin.take());
            }
        } else {
            let stdout = process.stdout.as_ref().expect("stdout is piped");
            let stderr = process.stderr.as_ref().expect("stderr is piped");
            let mut descriptors = [PollFd::new(stdout, PollFlags::IN), PollFd::new(stderr, PollFlags::IN)];
            poll(&mut descriptors, Some(&timeout)).expect("the child pipes can be polled");
            if descriptors[0]
                .revents()
                .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
            {
                stdout_eof = drain_pipe(stdout, &mut captured_stdout, deadline) || stdout_eof;
            }
            if descriptors[1]
                .revents()
                .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
            {
                stderr_eof = drain_pipe(stderr, &mut diagnostics, deadline) || stderr_eof;
            }
        }
        if status.is_none() {
            status = process.try_wait().expect("the child is observable");
        }
        if status.is_some() && stdout_eof && stderr_eof && input_left.is_none() {
            break;
        }
    }
    let completed = status.is_some();
    let mut process = child.0.take().expect("the child is still owned");
    if !completed {
        process.kill().expect("the bounded test can stop its owned child");
        let reap_deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < reap_deadline {
            drain_ready(&mut process, &mut captured_stdout, &mut diagnostics, reap_deadline);
            let timeout = Timespec {
                tv_sec: 0,
                tv_nsec: 10_000_000,
            };
            let stdout = process.stdout.as_ref().expect("stdout is piped");
            let stderr = process.stderr.as_ref().expect("stderr is piped");
            let mut descriptors = [PollFd::new(stdout, PollFlags::IN), PollFd::new(stderr, PollFlags::IN)];
            poll(&mut descriptors, Some(&timeout)).expect("the stopped child can be polled");
        }
        drain_ready(&mut process, &mut captured_stdout, &mut diagnostics, reap_deadline);
    }
    let status = process.wait().expect("the exact child is reaped");
    let diagnostics = String::from_utf8_lossy(&diagnostics);
    let captured_stdout = String::from_utf8_lossy(&captured_stdout);
    assert!(
        diagnostics.contains(READY),
        "the child never entered its pipe test: {diagnostics}"
    );
    assert!(
        diagnostics.contains(PENDING),
        "the first public stdin read blocked instead of yielding while its pipe remained open without bytes: {diagnostics}"
    );
    assert!(completed, "the input test exceeded its bounded deadline: {diagnostics}");
    assert!(status.success(), "the public input test failed: {diagnostics}");
    assert!(captured_stdout.contains("1 passed"));
}

fn diagnostics_contain(bytes: &[u8], marker: &str) -> bool {
    String::from_utf8_lossy(bytes).contains(marker)
}

fn set_nonblocking(fd: impl AsFd) {
    let flags = fcntl_getfl(&fd).expect("the pipe flags are readable");
    fcntl_setfl(&fd, flags | OFlags::NONBLOCK).expect("the pipe is nonblocking");
}

fn drain_pipe(fd: impl AsFd, into: &mut Vec<u8>, deadline: Instant) -> bool {
    let mut bytes = [0; 8192];
    while Instant::now() < deadline {
        match rustix::io::read(&fd, &mut bytes) {
            Ok(0) => return true,
            Ok(count) => into.extend_from_slice(&bytes[..count]),
            Err(Errno::INTR) => continue,
            Err(Errno::WOULDBLOCK) => return false,
            Err(error) => panic!("the child pipe is readable: {error}"),
        }
    }
    false
}

fn drain_ready(process: &mut Child, stdout: &mut Vec<u8>, stderr: &mut Vec<u8>, deadline: Instant) {
    if let Some(pipe) = process.stdout.as_ref() {
        let _ = drain_pipe(pipe, stdout, deadline);
    }
    if let Some(pipe) = process.stderr.as_ref() {
        let _ = drain_pipe(pipe, stderr, deadline);
    }
}

struct OwnedChild(Option<Child>);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
