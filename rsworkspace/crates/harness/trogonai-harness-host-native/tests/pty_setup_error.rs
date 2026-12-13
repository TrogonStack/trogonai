//! Native terminal refusal retains its setup step and returned and same-thread OS errors.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::PathBuf;
use std::process::{Child, Command as OsCommand, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use trogon_std::env::{ReadEnv as _, SystemEnv};

use futures_executor::block_on;
use rustix::io::Errno;
use rustix::process::{Resource, getrlimit, setrlimit};
use trogonai_harness_host::Command;
use trogonai_harness_host::terminal_session::{TerminalLaunch, TerminalSessionError, TerminalSessions, TerminalSize};
use trogonai_harness_host_native::terminal_session::NativeTerminalSessions;

const CHILD_FLAG: &str = "TROGONAI_AGENT_PTY_SETUP_ERROR_CHILD";
const VERIFIED: &str = "PTY_SETUP_ERROR_VERIFIED";

struct OwnedLog(PathBuf);

impl OwnedLog {
    fn create() -> (Self, File) {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("fixture timestamp")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-pty-setup-error-{}-{stamp}.log", std::process::id()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .expect("create test-owned child log");
        (Self(path), file)
    }

    fn read(&self) -> String {
        std::fs::read_to_string(&self.0).expect("read test-owned child log")
    }
}

impl Drop for OwnedLog {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[test]
fn native_pty_refusal_retains_its_setup_stage_and_errno() {
    let (log, file) = OwnedLog::create();
    let mut child = OwnedChild(
        OsCommand::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "pty_setup_error_child", "--ignored", "--nocapture"])
            .env(CHILD_FLAG, "1")
            .stdin(Stdio::null())
            .stdout(file.try_clone().expect("clone child log"))
            .stderr(file)
            .spawn()
            .expect("spawn isolated descriptor-limit helper"),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let exit = loop {
        if let Some(exit) = child.0.try_wait().expect("observe child completion") {
            break exit;
        }
        if Instant::now() >= deadline {
            child.0.kill().expect("kill timed-out owned child");
            child.0.wait().expect("reap timed-out owned child");
            panic!("PTY setup helper exceeded 30 seconds: {}", log.read());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = log.read();
    assert!(exit.success(), "PTY setup helper failed: {output}");
    assert!(
        output.contains(VERIFIED),
        "PTY setup helper did not verify its refusal: {output}"
    );
}

#[test]
#[ignore = "isolated descriptor-limit helper invoked by its owning test"]
fn pty_setup_error_child() {
    assert_eq!(
        SystemEnv.var_os(CHILD_FLAG).as_deref(),
        Some(std::ffi::OsStr::new("1")),
        "descriptor-limit helper must be launched by its owning test"
    );
    let sessions = NativeTerminalSessions::new();
    let launch = TerminalLaunch::bare(
        Command::new("/bin/sh")
            .arg("-c")
            .arg("exit 0")
            .with_only(BTreeMap::new()),
        TerminalSize::new(24, 80),
    );
    let expected_raw_errno = Errno::MFILE.raw_os_error();
    let expected_errno = format!(" errno={expected_raw_errno}");
    let expected_os_errno = format!(" os_errno=Some({expected_raw_errno})");
    let opening = sessions.open(launch);
    // Initialize the executor before deliberately denying new descriptors.
    block_on(std::future::ready(()));
    let original = getrlimit(Resource::Nofile);
    let mut denied = getrlimit(Resource::Nofile);
    denied.current = Some(0);
    setrlimit(Resource::Nofile, denied).expect("install child-only descriptor refusal");
    let seed_result = std::fs::File::open("/dev/null");
    let seed_os_errno = std::io::Error::last_os_error().raw_os_error();
    let seed_errno = seed_result.as_ref().err().and_then(std::io::Error::raw_os_error);
    let result = block_on(opening);
    setrlimit(Resource::Nofile, original).expect("restore child descriptor limit before reporting");

    assert_eq!(
        seed_errno,
        Some(expected_raw_errno),
        "the child descriptor ceiling must refuse the standard-file errno seed"
    );
    assert_eq!(
        seed_os_errno,
        Some(expected_raw_errno),
        "the standard-file refusal must seed the same-thread OS errno"
    );
    let detail = match result {
        Err(TerminalSessionError::Refused(detail)) => detail,
        Err(error) => panic!("descriptor refusal must reach the terminal seam: {error:?}"),
        Ok(handle) => {
            block_on(handle.close(Duration::from_millis(100)));
            panic!("zero descriptor ceiling must refuse a new terminal");
        }
    };
    assert!(
        detail.starts_with("no pseudo-terminal was available to open"),
        "PTY refusal must retain its public context: {detail}"
    );
    assert!(
        detail.contains("stage=openpt"),
        "public PTY refusal must retain its setup stage: {detail}"
    );
    assert!(
        detail.contains(&expected_errno),
        "public PTY refusal must retain its returned errno: {detail}"
    );
    assert!(
        detail.contains(&expected_os_errno),
        "public PTY refusal must retain its same-thread OS errno: {detail}"
    );
    println!("{VERIFIED}");
}
