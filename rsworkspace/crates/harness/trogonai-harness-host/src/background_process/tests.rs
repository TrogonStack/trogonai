use super::*;

fn token(text: &str) -> ProcessInstanceToken {
    text.parse().expect("a well formed token")
}

struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

#[test]
fn a_host_that_says_nothing_refuses_everything_and_identifies_nothing() {
    let host = UnavailableProcesses;
    assert_eq!(host.capture_token("1"), Err(BackgroundProcessError::Unsupported));
    assert_eq!(
        host.signal_process("1", &token("linux:0123456789abcdef0123456789abcdef:7")),
        Err(BackgroundProcessError::Unsupported)
    );
    assert_eq!(
        host.match_token("1", &token("linux:0123456789abcdef0123456789abcdef:7")),
        TokenMatch::Unavailable
    );
}

#[test]
fn a_captured_token_answers_whether_the_run_is_the_same_one() {
    let expected = token("linux:0123456789abcdef0123456789abcdef:7");
    let other = token("linux:0123456789abcdef0123456789abcdef:9");
    assert_eq!(
        Capturing(Ok(expected.clone())).match_token("1", &expected),
        TokenMatch::Matched
    );
    assert_eq!(Capturing(Ok(other)).match_token("1", &expected), TokenMatch::Mismatched);
}

#[test]
fn a_process_that_is_gone_is_told_apart_from_a_host_that_cannot_say() {
    let expected = token("linux:0123456789abcdef0123456789abcdef:7");
    assert_eq!(
        Capturing(Err(BackgroundProcessError::ProcessNotFound)).match_token("1", &expected),
        TokenMatch::Missing
    );
    assert_eq!(
        Capturing(Err(BackgroundProcessError::IdentityUnavailable)).match_token("1", &expected),
        TokenMatch::Unavailable
    );
    assert_eq!(
        Capturing(Err(BackgroundProcessError::InvalidPid)).match_token("1", &expected),
        TokenMatch::Unavailable
    );
}
