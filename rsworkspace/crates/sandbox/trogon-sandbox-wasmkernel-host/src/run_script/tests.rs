mod constants;

use std::collections::BTreeMap;
use std::process;
use std::time::Duration;

use trogon_sandbox_contract::EnvVarName;
use trogon_sandbox_wasmkernel_protocol::{Command, Env, GuestPath, RequestId, TimeLimit, Who};

use self::constants::SHELL;
use super::*;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn request<const N: usize>(command: [&str; N]) -> TestResult<RunRequest> {
    Ok(RunRequest {
        id: RequestId::new(1),
        command: Command::new(command)?,
        cwd: None,
        env: Env::default(),
        who: Who::User,
        time_limit_ms: TimeLimit::new(Duration::from_secs(1))?,
        max_output_bytes: None,
    })
}

/// Runs the script in this machine's shell, with NUL after each argument the program gets.
fn arguments(args: &[&str]) -> TestResult<Vec<String>> {
    let argv = ["/usr/bin/printf", r"%s\0"].into_iter().chain(args.iter().copied());
    let script = run_script(&RunRequest {
        command: Command::new(argv)?,
        ..request(["true"])?
    })?;
    let output = process::Command::new(SHELL).args(["-c", &script]).output()?;
    let text = String::from_utf8(output.stdout)?;
    Ok(text.split_terminator('\0').map(String::from).collect())
}

#[test]
fn a_shell_hands_every_argument_on_unchanged() -> TestResult {
    let args = [
        "",
        "a b",
        "it's",
        "''",
        "\"q\"",
        "$HOME",
        "$(id)",
        "`id`",
        "\\",
        "\\'",
        "a\nb\n",
        "-n",
        "--",
        "*",
        "~",
        ";",
        "&&",
        "|",
        "#",
        "!",
        "é\u{1F980}",
        "\t",
    ];
    assert_eq!(arguments(&args)?, args);
    Ok(())
}

#[test]
fn a_variable_reaches_the_program_unchanged() -> TestResult {
    let value = "it's $HOME\n`id` \"x\"";
    let env = Env::new(BTreeMap::from([(EnvVarName::new("V")?, value.into())]))?;
    let script = run_script(&RunRequest {
        env,
        ..request(["/usr/bin/printenv", "V"])?
    })?;
    let output = process::Command::new(SHELL).args(["-c", &script]).output()?;
    assert_eq!(String::from_utf8(output.stdout)?, format!("{value}\n"));
    Ok(())
}

#[test]
fn a_command_longer_than_one_frame_is_refused_before_it_starts() -> TestResult {
    let room = MAX_COMMAND_BYTES - "trap - EXIT\nexec -- ''".len();
    assert_eq!(run_script(&request([&"x".repeat(room)])?)?.len(), MAX_COMMAND_BYTES);
    assert!(run_script(&request([&"x".repeat(room + 1)])?).is_err());
    let with_cwd = RunRequest {
        cwd: Some(GuestPath::new("/")?),
        ..request([&"x".repeat(room)])?
    };
    assert!(run_script(&with_cwd).is_err());
    Ok(())
}
