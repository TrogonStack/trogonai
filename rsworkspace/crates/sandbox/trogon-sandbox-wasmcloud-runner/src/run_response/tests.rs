use super::*;

#[test]
fn renders_the_exact_shape_and_key_order() {
    let json = RunResponse {
        exit: ExitStatus::Ok,
        stdout: b"hi\n",
        stderr: b"",
        stdout_truncated: false,
        stderr_truncated: true,
    }
    .to_json();
    assert_eq!(
        json,
        r#"{"exit":"ok","stdout":"aGkK","stderr":"","stdout_truncated":false,"stderr_truncated":true}"#
    );
}

#[test]
fn err_exit_is_spelled_err() {
    let json = RunResponse {
        exit: ExitStatus::Err,
        stdout: b"",
        stderr: b"x",
        stdout_truncated: true,
        stderr_truncated: false,
    }
    .to_json();
    assert_eq!(
        json,
        r#"{"exit":"err","stdout":"","stderr":"eA==","stdout_truncated":true,"stderr_truncated":false}"#
    );
}
