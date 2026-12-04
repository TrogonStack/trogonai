use super::*;

#[test]
fn decodes_the_runner_shape() {
    let body = br#"{"exit":"ok","stdout":"aGkK","stderr":"","stdout_truncated":false,"stderr_truncated":true}"#;
    let outcome = RunOutcome::from_json(body).expect("decodes");
    assert_eq!(outcome.exit, RunExit::Ok);
    assert_eq!(outcome.stdout, b"hi\n");
    assert!(outcome.stderr.is_empty());
    assert!(!outcome.stdout_truncated && outcome.stderr_truncated);
}

#[test]
fn decodes_an_err_exit() {
    let body = br#"{"exit":"err","stdout":"","stderr":"","stdout_truncated":false,"stderr_truncated":false}"#;
    assert_eq!(RunOutcome::from_json(body).expect("decodes").exit, RunExit::Err);
}

#[test]
fn bad_base64_and_bad_json_are_typed() {
    let bad = br#"{"exit":"ok","stdout":"!!","stderr":"","stdout_truncated":false,"stderr_truncated":false}"#;
    assert!(matches!(RunOutcome::from_json(bad), Err(InvokeError::Base64(_))));
    assert!(matches!(RunOutcome::from_json(b"nope"), Err(InvokeError::Decode(_))));
}
