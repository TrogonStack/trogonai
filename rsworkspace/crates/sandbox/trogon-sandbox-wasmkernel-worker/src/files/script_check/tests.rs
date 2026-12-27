use trogon_sandbox_contract::FileOpErrorKind::*;
use trogon_sandbox_contract::{FileOpResponse, OutputStream};

use super::*;
use crate::host::OutputSink as _;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn response(exit_code: i32, stderr: &str) -> Result<FileOpResponse, Box<dyn std::error::Error>> {
    let mut output = ScriptOutput::new(0);
    output.exit_code = exit_code;
    output.push(OutputStream::Stderr, stderr.as_bytes());
    match checked(output, &FilePath::new("/", "/a")?) {
        Ok(_) => Err("no failure".into()),
        Err(error) => Ok(error.response()),
    }
}

#[test]
fn a_failed_script_becomes_the_reason_a_caller_can_act_on() -> TestResult {
    for (exit_code, stderr, expected) in [
        (EXIT_EXISTS, "", AlreadyExists),
        (EXIT_NOT_A_DIRECTORY, "", NotADirectory),
        (EXIT_IS_A_DIRECTORY, "", IsADirectory),
        (EXIT_NOT_A_FILE, "", InvalidRequest),
        (1, "stat: can't stat '/a': Permission denied", PermissionDenied),
        (1, "mkdir: can't create directory '/a': Not a directory", NotADirectory),
        (1, "rmdir: '/a': Directory not empty", DirectoryNotEmpty),
        (1, "dd: error writing '/a': No space left on device", Io),
        (-1, "", Io),
    ] {
        let response = response(exit_code, stderr)?;
        assert!(
            matches!(&response, FileOpResponse::Failed { kind, message } if *kind == expected && message.starts_with("/a: ")),
            "{exit_code} {stderr}: {response:?}"
        );
    }
    let missing = response(1, "stat: can't stat '/a': No such file or directory")?;
    assert_eq!(missing, FileOpResponse::NotFound { path: "/a".into() });
    Ok(())
}
