use super::*;

#[test]
fn a_language_server_host_never_forwards_stderr() {
    assert!(!LspProcesses::new(Vec::new(), Vec::new()).forward_stderr);
    assert!(LspProcesses::forwarding_stderr(Vec::new(), Vec::new()).forward_stderr);
}

#[test]
fn forwarded_stderr_marks_the_middle_it_lost() {
    let mut whole = trogonai_harness_host::StderrCapture::new(64, 64);
    whole.push(b"the reason\n");
    assert_eq!(stderr_bytes(&whole), b"the reason\n");

    let mut cut = trogonai_harness_host::StderrCapture::new(4, 4);
    cut.push(b"head-middle-tail");
    let bytes = stderr_bytes(&cut);
    assert!(bytes.starts_with(b"head"), "{bytes:?}");
    assert!(bytes.ends_with(b"tail"), "{bytes:?}");
    assert!(bytes.windows(5).any(|window| window == b"[...]"), "{bytes:?}");
}

fn allowed() -> Vec<AllowedCommand> {
    vec![AllowedCommand {
        program: "rust-analyzer".to_owned(),
        args: Vec::new(),
        env: BTreeMap::from([("RA_LOG".to_owned(), "error".to_owned())]),
    }]
}

fn request(program: &str, args: &[&str], cwd: Option<&str>) -> values::Command {
    values::Command {
        program: program.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: cwd.map(str::to_owned),
        env: vec![("RA_LOG".to_owned(), "error".to_owned())],
        parent_environment: values::ParentEnvironment::Cleared,
        timeout_millis: None,
        stdin: None,
    }
}

#[test]
fn a_configured_command_in_a_root_is_admitted() {
    let roots = vec![PathBuf::from("/work")];
    assert_eq!(
        admit(&allowed(), &roots, &request("rust-analyzer", &[], Some("/work/crate"))),
        Ok(PathBuf::from("/work/crate"))
    );
}

#[test]
fn a_command_differing_in_program_arguments_or_environment_is_not_configured() {
    let roots = vec![PathBuf::from("/work")];
    let mut other_env = request("rust-analyzer", &[], Some("/work"));
    other_env.env = vec![("RA_LOG".to_owned(), "trace".to_owned())];
    for refused in [
        request("sh", &[], Some("/work")),
        request("rust-analyzer", &["--version"], Some("/work")),
        other_env,
    ] {
        assert_eq!(admit(&allowed(), &roots, &refused), Err(Refusal::NotConfigured));
    }
}

#[test]
fn a_working_directory_outside_every_root_or_climbing_out_is_refused() {
    let roots = vec![PathBuf::from("/work")];
    for cwd in [None, Some("/etc"), Some("/work/../etc"), Some("work")] {
        assert_eq!(
            admit(&allowed(), &roots, &request("rust-analyzer", &[], cwd)),
            Err(Refusal::OutsideRoots),
            "{cwd:?}"
        );
    }
}

#[test]
fn initial_input_or_a_repeated_variable_is_malformed() {
    let roots = vec![PathBuf::from("/work")];
    let mut with_input = request("rust-analyzer", &[], Some("/work"));
    with_input.stdin = Some(b"x".to_vec());
    let mut repeated = request("rust-analyzer", &[], Some("/work"));
    repeated.env.push(("RA_LOG".to_owned(), "error".to_owned()));
    for refused in [with_input, repeated] {
        assert_eq!(admit(&allowed(), &roots, &refused), Err(Refusal::Malformed));
    }
}
