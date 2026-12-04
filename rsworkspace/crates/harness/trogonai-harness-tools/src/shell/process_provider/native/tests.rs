use super::*;
use trogonai_harness_types::process_token::ProcessInstanceToken;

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
