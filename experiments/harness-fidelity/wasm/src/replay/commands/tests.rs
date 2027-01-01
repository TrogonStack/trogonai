use super::*;
use futures_executor::block_on;

fn fixture(freehand: bool) -> Commands {
    Commands::new(
        MemoryFileSystem::new(),
        "/trial/tree/workspace".into(),
        "/trial/tree/home/.trogonai-agent/sessions/id".into(),
        freehand,
        false,
    )
}
fn invocation(commands: &Commands, script: &str) -> Command {
    let wrapper = if commands.freehand {
        LOGIN.into()
    } else {
        format!("{OFFLINE}{NONLOGIN}")
    };
    Command::new("bash")
        .current_dir(&commands.cwd)
        .arg("-c")
        .arg(wrapper)
        .arg("bash")
        .arg(script)
}

#[test]
fn shell_identity_follows_the_launch_mode() -> Result<()> {
    for (login, controlled, expected) in [
        (false, false, "/bin/bash"),
        (false, true, "/trial/tmp/bin/bash"),
        (true, false, "bash"),
        (true, true, "bash"),
    ] {
        let mut commands = fixture(login);
        commands.controlled_shell = controlled;
        let output = block_on(commands.run(invocation(&commands, r#"printf "$0""#)))?;
        assert_eq!(output.stdout, expected.as_bytes());
    }
    Ok(())
}

#[test]
fn timed_out_sequence_keeps_earlier_output_and_charges_only_the_deadline() -> Result<()> {
    let commands = fixture(false);
    let started = Commands::stopwatch();
    let cmd =
        invocation(&commands, "printf first; sleep 5; printf last").timeout(Duration::from_secs(2));
    let RetainedProcess::TimedOut { output, .. } =
        block_on(commands.run_cancellable_retaining(cmd, &CancelToken::new()))?
    else {
        bail!("expected timeout")
    };
    assert_eq!(output.stdout, b"first");
    assert_eq!(started(), Duration::from_secs(2));
    assert_eq!(commands.captures()[0]["timed_out"], true);
    Ok(())
}

#[test]
fn literal_repetition_expands_newlines_and_rejects_excessive_output() -> Result<()> {
    assert_eq!(
        repeated_text(r#"python3 -c "print('line\\n'*3)""#)?,
        "line\nline\nline\n\n"
    );
    assert_eq!(
        repeated_text(r#"python3 -c "print('B'*27)""#)?,
        "B".repeat(27) + "\n"
    );
    assert!(repeated_text(r#"python3 -c "print('B'*70000)""#).is_err());
    assert!(repeated_text(r#"python3 -c "print('B'*2);other""#).is_err());
    Ok(())
}

#[test]
fn transcript_updates_read_guest_files_and_cannot_redirect_to_other_paths() -> Result<()> {
    let commands = fixture(true);
    let path = commands.private.join("transcript.json");
    let _ = commands
        .files
        .clone()
        .with_file(&path, "old old")
        .with_bytes(commands.cwd.join("pixel.png"), vec![0, 1, 2]);
    let run = |script: &str| {
        block_on(commands.run(invocation(
            &commands,
            &format!("{}{script}", transcript::LOCATE),
        )))
    };
    run(r#"sed 's/old/new/g' "$t" > "$t.new" && mv "$t.new" "$t""#)?;
    assert_eq!(commands.files.snapshot(&path).as_deref(), Some("new new"));
    run(r#"image=$(base64 < pixel.png | tr -d '\n')
printf 'image=%s' "$image" > "$t""#)?;
    assert_eq!(
        commands.files.snapshot(&path).as_deref(),
        Some("image=AAEC")
    );
    assert!(run(r#"printf 'bad' > "other""#).is_err());
    assert_eq!(
        commands.files.snapshot(&path).as_deref(),
        Some("image=AAEC")
    );
    Ok(())
}

#[test]
fn exported_environment_comes_from_the_shell_binding() -> Result<()> {
    let commands = fixture(false);
    let mut cmd = invocation(&commands, "env | grep '^PI_'");
    cmd.env.insert("PI_MODEL".into(), "synthetic".into());
    cmd.env.insert("PI_CODING_AGENT".into(), "true".into());
    let output = block_on(commands.run(cmd))?;
    assert_eq!(
        output.stdout,
        b"PI_CODING_AGENT=true\nPI_SKIP_VERSION_CHECK=1\nPI_MODEL=synthetic\nPI_OFFLINE=1\n"
    );
    assert!(block_on(commands.run(invocation(&commands, "echo unsupported"))).is_err());
    assert!(
        block_on(commands.run(invocation(&commands, "true").current_dir("/elsewhere"))).is_err()
    );
    Ok(())
}
