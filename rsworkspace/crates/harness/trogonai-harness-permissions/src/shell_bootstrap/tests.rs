use super::*;

#[test]
fn a_shell_with_nothing_queued_only_says_it_came_up() {
    assert_eq!(
        bootstrap_script(ShellKind::Zsh, "/tmp/trogonai'bin", "/tmp/control", "nonce", None),
        "set +x; export AI_AGENT=trogonai-agent; '/tmp/trogonai'\"'\"'bin' '--trogonai-internal-terminal-control' \
             '/tmp/control' 'nonce' 'shell-ready' || exit 125\n"
    );
}

#[test]
fn a_queued_command_is_read_from_a_file_rather_than_pasted_in() {
    let script = bootstrap_script(
        ShellKind::Zsh,
        "/tmp/trogonai",
        "/tmp/control",
        "nonce",
        Some("/tmp/command"),
    );

    assert!(
        script.starts_with(
            "set +x; export AI_AGENT=trogonai-agent; trogonai_terminal_command=$(< '/tmp/command') || exit 125; "
        ),
        "{script}"
    );
    assert!(script.contains("'command-started'"), "{script}");
    assert!(
        script.contains("|| exit 125; \\builtin unsetopt equals; builtin eval --"),
        "{script}"
    );
    assert!(script.ends_with("exit \"$trogonai_terminal_status\"\n"), "{script}");
    assert!(!script.contains("shell-ready' || exit 125\n"), "{script}");
}

#[test]
fn only_zsh_is_told_to_keep_words_that_start_with_equals_literal() {
    let bash = bootstrap_script(
        ShellKind::Bash,
        "/tmp/trogonai",
        "/tmp/control",
        "nonce",
        Some("/tmp/command"),
    );

    assert!(bash.contains("|| exit 125; builtin eval --"), "{bash}");
    assert!(!bash.contains("unsetopt"), "{bash}");
}

#[test]
fn a_path_that_could_end_the_quoting_does_not() {
    assert_eq!(source_command("/tmp/bootstrap'file"), ". '/tmp/bootstrap'\"'\"'file'\n");

    let script = bootstrap_script(ShellKind::Zsh, "/bin/trogonai", "/tmp/'; rm -rf /; '", "n", None);
    assert!(script.contains("'/tmp/'\"'\"'; rm -rf /; '\"'\"''"), "{script}");
}

#[test]
fn both_moments_are_announced_in_the_order_they_happen() {
    let script = bootstrap_script(
        ShellKind::Zsh,
        "/bin/trogonai",
        "/tmp/control",
        "nonce",
        Some("/tmp/command"),
    );
    let ready = script.find(SHELL_READY_EVENT).expect("the shell announces");
    let started = script.find(COMMAND_STARTED_EVENT).expect("the command announces");
    assert!(ready < started, "{script}");
}

#[cfg(unix)]
#[test]
fn a_queued_command_sees_trogonai_as_the_agent_over_an_inherited_one() {
    let Some(bash) = ["/bin/bash", "/usr/bin/bash"]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
    else {
        eprintln!("skipping: bash is not installed");
        return;
    };
    let root = std::env::temp_dir().join(format!("trogonai-bootstrap-agent-{}-{}", std::process::id(), line!()));
    std::fs::create_dir_all(&root).expect("fixture directory");
    let command_path = root.join("command");
    std::fs::write(&command_path, "printf '%s' \"$AI_AGENT\"").expect("command file");
    let script = bootstrap_script(
        ShellKind::Bash,
        "true",
        "/tmp/control",
        "nonce",
        Some(command_path.to_str().expect("utf-8 path")),
    );

    let output = std::process::Command::new(bash)
        .arg("-c")
        .arg(&script)
        .env("AI_AGENT", "other-agent")
        .output()
        .expect("bash runs the bootstrap");
    let _ = std::fs::remove_dir_all(&root);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "trogonai-agent");
}

#[cfg(unix)]
#[test]
fn a_queued_zsh_command_keeps_words_that_start_with_equals_literal() {
    let zsh = "/bin/zsh";
    if !std::path::Path::new(zsh).is_file() {
        eprintln!("skipping: zsh is not installed");
        return;
    }
    let root = std::env::temp_dir().join(format!("trogonai-bootstrap-equals-{}-{}", std::process::id(), line!()));
    std::fs::create_dir_all(&root).expect("fixture directory");
    let command_path = root.join("command");
    std::fs::write(
        &command_path,
        "echo before; echo ======; [ x == x ] && echo same; echo after",
    )
    .expect("command file");
    let script = bootstrap_script(
        ShellKind::Zsh,
        "true",
        "/tmp/control",
        "nonce",
        Some(command_path.to_str().expect("utf-8 path")),
    );

    let output = std::process::Command::new(zsh)
        .arg("-f")
        .arg("-c")
        .arg(&script)
        .output()
        .expect("zsh runs the bootstrap");
    let _ = std::fs::remove_dir_all(&root);

    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "before\n======\nsame\nafter\n");
}
