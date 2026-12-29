#[cfg(any(target_os = "linux", target_os = "macos"))]
use trogonai_harness_host::Tracer;
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use trogonai_harness_host_native::background_process::NativeBackgroundProcesses;
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

use super::NativeShellProcesses;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod signal_tests;

fn token(text: &str) -> ProcessInstanceToken {
    text.parse().expect("a well formed token")
}

#[test]
fn the_native_provider_exposes_capture_match_and_signal() {
    let provider = NativeShellProcesses;
    assert!(matches!(
        provider.capture_token("not-a-pid"),
        Err(BackgroundProcessError::InvalidPid)
    ));
    let expected = token("linux:0123456789abcdef0123456789abcdef:7");
    assert_eq!(
        Capturing(Err(BackgroundProcessError::IdentityUnavailable)).match_token("1", &expected),
        TokenMatch::Unavailable
    );
    assert!(matches!(
        provider.signal_process("1", &expected),
        Err(BackgroundProcessError::IdentityMismatch) | Err(BackgroundProcessError::IdentityIndeterminate)
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn the_shell_and_the_background_host_identify_the_same_process_instance() {
    let pid = std::process::id().to_string();
    let shell = NativeShellProcesses
        .capture_token(&pid)
        .expect("the current shell token");
    let host = NativeBackgroundProcesses::new(Tracer::disabled())
        .capture_token(&pid)
        .expect("the current host token");
    assert_eq!(shell, host);

    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string("/proc/self/stat").expect("the current process has a stat record");
        let (_, fields) = stat.rsplit_once(')').expect("the command name is parenthesized");
        // proc_pid_stat(5) numbers state as field 3 and starttime as field 22.
        let start_ticks = fields
            .split_ascii_whitespace()
            .nth(22 - 3)
            .expect("the start time in clock ticks");
        assert_eq!(shell.as_str().rsplit(':').next(), Some(start_ticks));
    }
}

#[test]
fn a_mismatched_token_refuses_to_signal() {
    let expected = token("linux:0123456789abcdef0123456789abcdef:7");
    let other = token("linux:0123456789abcdef0123456789abcdef:9");
    assert_eq!(Capturing(Ok(other)).match_token("1", &expected), TokenMatch::Mismatched);
    assert_eq!(
        Capturing(Err(BackgroundProcessError::ProcessNotFound)).match_token("1", &expected),
        TokenMatch::Missing
    );
}

struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}
