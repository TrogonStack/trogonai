use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Output};

use super::{ContainerFixtureError, DockerContainer, docker_ran, docker_stdout};

fn exited(code: i32, stdout: &str, stderr: &str) -> io::Result<Output> {
    Ok(Output {
        status: ExitStatus::from_raw(code << 8),
        stdout: stdout.into(),
        stderr: stderr.into(),
    })
}

#[test]
fn a_returned_error_prints_as_its_message() {
    let error = ContainerFixtureError::new("the registry did not become ready");
    assert_eq!(
        error.to_string(),
        "container fixture failed: the registry did not become ready"
    );
    assert_eq!(format!("{error:?}"), error.to_string());
}

#[test]
fn no_later_line_of_engine_output_looks_like_a_new_error() {
    let error = docker_stdout(
        "start the registry",
        exited(125, "", "Trying to pull\nError: no such image\n"),
    );
    let text = error.err().map(|error| error.to_string()).unwrap_or_default();
    assert_eq!(
        text,
        "container fixture failed: start the registry: docker exit status: 125: Trying to pull\n    \
                 Error: no such image"
    );
}

#[test]
fn a_missing_docker_command_is_a_fixture_failure() {
    let missing = Err(io::Error::from(io::ErrorKind::NotFound));
    let text = DockerContainer::from_run("the registry", missing)
        .err()
        .map(|error| error.to_string());
    assert!(text.is_some_and(|text| text.starts_with("container fixture failed: start the registry: run docker: ")));
}

#[test]
fn a_docker_command_that_succeeds_gives_its_trimmed_output() {
    let output = docker_stdout("find the address", exited(0, "127.0.0.1:41000\n", "a warning"));
    assert!(output.is_ok_and(|output| output == "127.0.0.1:41000"));
}

#[test]
fn only_an_engine_that_could_not_run_the_container_is_a_fixture_failure() -> io::Result<()> {
    assert!(docker_ran("start the probe", &exited(125, "", "no such image")?).is_err());
    assert!(docker_ran("start the probe", &exited(1, "", "the container failed")?).is_ok());
    Ok(())
}
