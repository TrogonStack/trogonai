use std::collections::BTreeMap;

use serde_json::{Value, json};
use trogon_sandbox_contract::LeaseError;
use trogon_sandbox_wasmkernel_protocol::OutputLimit;

use super::*;
use crate::working_dir::WorkingDir;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn capacities() -> TestResult<Capacities> {
    Ok(Capacities {
        cpus: 2,
        memory_mib: 512,
        max_running_per_sandbox: 16,
        max_time_limit_ms: TimeLimit::new(Duration::from_secs(100))?,
        max_output_bytes: OutputLimit::new(1),
        max_file_bytes: 1,
    })
}

fn spec() -> TestResult<AdmittedSpec> {
    Ok(AdmittedSpec {
        who: Who::User,
        working_dir: WorkingDir::new("/srv"),
        env: BTreeMap::from([
            (EnvVarName::new("KEPT")?, "lease".to_owned()),
            (EnvVarName::new("REPLACED")?, "lease".to_owned()),
        ]),
    })
}

fn parse(more: Value) -> TestResult<Result<CommandLaunch, CommandError>> {
    let mut request = json!({"lease_id": "lease", "command": ["ls", "-l"], "timeout_seconds": 5});
    if let (Some(request), Value::Object(more)) = (request.as_object_mut(), more) {
        request.extend(more);
    }
    Ok(CommandLaunch::parse(
        &serde_json::from_value(request)?,
        &spec()?,
        &capacities()?,
    ))
}

fn run(more: Value) -> TestResult<RunRequest> {
    Ok(parse(more)??.request(RequestId::new(1)))
}

fn vars(run: &RunRequest) -> BTreeMap<&str, &str> {
    run.env.iter().map(|(name, value)| (name.as_str(), value)).collect()
}

#[test]
fn a_request_becomes_the_same_command_in_the_guest() -> TestResult {
    let run = run(json!({"env": {"REPLACED": "call"}}))?;
    assert_eq!(run.command.argv(), ["ls", "-l"]);
    assert_eq!((run.cwd, run.who), (Some(GuestPath::new("/srv")?), Who::User));
    assert_eq!(run.time_limit_ms.as_duration(), Duration::from_secs(5));
    assert_eq!(run.max_output_bytes, None);
    Ok(())
}

#[test]
fn a_command_has_the_leases_variables_its_own_and_its_id() -> TestResult {
    let launch = parse(json!({"env": {"REPLACED": "call"}}))??;
    let id = launch.execution_id.as_str().to_owned();
    let run = launch.request(RequestId::new(1));
    let expected = [
        ("KEPT", "lease"),
        ("REPLACED", "call"),
        ("SANDBOX_EXECUTION_ID", id.as_str()),
    ];
    assert_eq!(vars(&run), BTreeMap::from(expected));
    Ok(())
}

#[test]
fn a_command_starts_where_its_user_and_cwd_say() -> TestResult {
    for (more, who, cwd) in [
        (json!({"cwd": "sub"}), Who::User, "/srv/sub"),
        (json!({"cwd": "/etc"}), Who::User, "/etc"),
        (json!({"run_as_user": "user"}), Who::User, "/home/user"),
        (json!({"run_as_user": "root"}), Who::Root, "/root"),
        (json!({"run_as_user": "root", "cwd": "sub"}), Who::Root, "/root/sub"),
    ] {
        let run = run(more.clone())?;
        assert_eq!((run.who, run.cwd), (who, Some(GuestPath::new(cwd)?)), "{more}");
    }
    Ok(())
}

#[test]
fn what_a_wasmkernel_command_cannot_do_is_refused() -> TestResult {
    for (more, named) in [
        (json!({"detached": true, "stdin": "interactive"}), "stdin"),
        (json!({"detached": true, "deadline": "lease"}), "timeout_seconds"),
        (json!({"detached": true, "process": {"name": "web"}}), "process names"),
        (
            json!({"detached": true, "require_launch_cancellation": true}),
            "cancellation",
        ),
        (json!({"run_as_user": "nobody"}), "run_as_user"),
        (json!({"env": {"A-B": "1"}}), "env"),
        (json!({"env": {"A": "\u{0}"}}), "NUL"),
        (json!({"command": []}), "no program"),
        (json!({"command": ["ls", "\u{0}"]}), "NUL"),
        (json!({"cwd": "/a\u{0}"}), "cwd"),
        (json!({"timeout_seconds": 0}), "timeout_seconds"),
        (json!({"timeout_seconds": 101}), "from 1 to 100"),
    ] {
        let error = match parse(more.clone())? {
            Ok(_) => return Err(format!("accepted {more}").into()),
            Err(error) => error.denial(),
        };
        assert!(
            matches!(&error, LeaseError::InvalidSpec { reason } if reason.contains(named)),
            "{more}: {error}"
        );
    }
    Ok(())
}
