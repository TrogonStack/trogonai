use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::*;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
const PTY_CHILD: &str = "TROGONAI_AGENT_NATIVE_STANDARD_INPUT_PTY_CHILD";
#[cfg(unix)]
const READY: &str = "trogonai-native-standard-input-pty-ready";

#[test]
fn reading_zero_bytes_never_blocks_on_whatever_this_process_inherited_as_stdin() {
    #[cfg(unix)]
    if SystemEnv.var_os(PTY_CHILD).is_some() {
        assert!(rustix::termios::isatty(std::io::stdin()));
        eprintln!("{READY}");
    }
    // A non-empty buffer would block on a real terminal with nothing
    // typed, which is not a bound this test can rely on: POSIX and
    // Windows both promise a zero-length read returns at once without
    // touching the stream's actual readiness, so this is the one call
    // this seam can make deterministically in a test process.
    let mut buffer: [u8; 0] = [];
    let read = futures_executor::block_on(NativeStandardInput::new().read(&mut buffer));
    assert_eq!(read, Ok(0));
}

#[cfg(unix)]
#[test]
fn an_empty_read_returns_without_input_from_a_real_open_pty() {
    run_test_in_pty(
        "standard_input::tests::reading_zero_bytes_never_blocks_on_whatever_this_process_inherited_as_stdin",
        b"",
    );
}

#[cfg(unix)]
#[test]
fn a_nonempty_read_preserves_real_pty_input() {
    if SystemEnv.var_os(PTY_CHILD).is_some() {
        assert!(rustix::termios::isatty(std::io::stdin()));
        eprintln!("{READY}");
        let mut buffer = [0; 128];
        let read = futures_executor::block_on(NativeStandardInput::new().read(&mut buffer))
            .expect("preset terminal input can be read");
        assert_eq!(&buffer[..read], b"stdin-probe\n");
        return;
    }
    run_test_in_pty(
        "standard_input::tests::a_nonempty_read_preserves_real_pty_input",
        b"stdin-probe\n",
    );
}

#[cfg(unix)]
fn run_test_in_pty(test_name: &str, input: &[u8]) {
    struct OwnedChild(Option<Child>);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if let Some(child) = self.0.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    let crate::pty::Pty { master, slave } = crate::pty::open_pty().expect("a real PTY opens");
    let mut child = OwnedChild(Some(
        Command::new(std::env::current_exe().expect("the test executable has a path"))
            .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
            .env(PTY_CHILD, "1")
            .stdin(Stdio::from(slave))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the exact public-API test starts"),
    ));
    if !input.is_empty() {
        crate::pty::write_all_fd(&master, input, true).expect("preset PTY input is writable");
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let completed = loop {
        if child
            .0
            .as_mut()
            .expect("the owned child is present")
            .try_wait()
            .expect("the child remains observable")
            .is_some()
        {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let mut child = child.0.take().expect("the child remains owned until cleanup");
    if !completed {
        child.kill().expect("the outer deadline can terminate its owned child");
    }
    let output = child.wait_with_output().expect("the owned child is reaped");
    drop(master);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stderr.contains(READY),
        "the child never entered the real PTY test: {stderr}"
    );
    assert!(
        completed,
        "the public stdin read blocked beyond the outer deadline with the PTY open: {stdout}; {stderr}"
    );
    assert!(
        output.status.success(),
        "the public stdin test failed: {stdout}; {stderr}"
    );
    assert!(stdout.contains("1 passed"), "the exact test did not run: {stdout}");
}
