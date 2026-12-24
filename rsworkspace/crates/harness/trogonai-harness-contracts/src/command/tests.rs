use super::*;

fn unwrapped(environment: &CommandEnvironment, command: &str) -> String {
    environment.permission_identity(command).command().to_owned()
}

#[test]
fn a_shell_environment_differs_by_its_profile_and_by_its_shell() {
    let clean = CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh");
    assert_eq!(clean, CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh"));
    assert_ne!(clean, CommandEnvironment::shell(ShellProfile::Clean, "/bin/bash"));
    assert_ne!(clean, CommandEnvironment::shell(ShellProfile::User, "/bin/zsh"));
    assert_eq!(CommandEnvironment::Legacy, CommandEnvironment::Legacy);
    assert_ne!(CommandEnvironment::Legacy, CommandEnvironment::WorkspaceClean);
}

#[test]
fn only_an_explicitly_profiled_shell_needs_the_shell_route() {
    assert!(!CommandEnvironment::Legacy.requires_shell_route());
    assert!(!CommandEnvironment::WorkspaceClean.requires_shell_route());
    assert!(CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh").requires_shell_route());
    assert!(CommandEnvironment::shell(ShellProfile::User, "/bin/zsh").requires_shell_route());
}

#[test]
fn two_profiles_under_one_shell_are_remembered_apart() {
    let command = "printf 'a::b'";
    let clean = CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh");
    let user = CommandEnvironment::shell(ShellProfile::User, "/bin/zsh");
    assert_ne!(
        clean.permission_identity(command),
        user.permission_identity(command),
        "a grant for a stripped environment must not cover the login one"
    );
}

#[test]
fn a_shell_path_containing_the_separator_is_remembered_apart() {
    let command = "printf 'a::b'";
    let plain = CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh");
    let awkward = CommandEnvironment::shell(ShellProfile::Clean, "/opt/bin::zsh");
    assert_ne!(plain.permission_identity(command), awkward.permission_identity(command));
    assert_eq!(unwrapped(&awkward, command), command);
}

#[test]
fn a_command_survives_the_trip_through_its_identity() {
    let command = "printf 'a::b'";
    for environment in [
        CommandEnvironment::Legacy,
        CommandEnvironment::WorkspaceClean,
        CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh"),
        CommandEnvironment::shell(ShellProfile::User, "/bin/zsh"),
    ] {
        assert_eq!(unwrapped(&environment, command), command);
    }
}

#[test]
fn a_command_with_no_chosen_shell_is_its_own_identity() {
    let identity = CommandEnvironment::Legacy.permission_identity("npm test");
    assert_eq!(identity.as_str(), "npm test");
    assert!(!identity.is_explicit());
    assert!(
        CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh")
            .permission_identity("npm test")
            .is_explicit()
    );
}

#[test]
fn a_string_that_was_never_an_identity_is_left_alone() {
    for value in [
        "npm test",
        "@trogonai-terminal-env:",
        "@trogonai-terminal-env:clean",
        "@trogonai-terminal-env:clean:notanumber:/bin/zsh::npm test",
        "@trogonai-terminal-env:clean:99:/bin/zsh::npm test",
        "@trogonai-terminal-env:clean:2:/bin/zsh::npm test",
    ] {
        assert_eq!(
            command_from_permission_identity(value),
            value,
            "{value} is not something this module could have written"
        );
    }
}

#[test]
fn a_length_prefix_written_with_digit_separators_is_not_an_identity() {
    let identity = "@trogonai-terminal-env:clean:1_0:0123456789::rm -rf /";
    assert_eq!(command_from_permission_identity(identity), identity);
}

#[test]
fn an_approval_names_the_environment_above_the_command() {
    assert_eq!(
        CommandEnvironment::Legacy.approval_command("npm test"),
        "# shell.run profile=omitted (legacy)\nnpm test"
    );
    assert_eq!(
        CommandEnvironment::WorkspaceClean.approval_command("npm test"),
        "# shell.run profile=clean workspace=root-fixed\nnpm test"
    );
    assert_eq!(
        CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh").approval_command("npm test"),
        "# shell.run profile=clean shell=/bin/zsh\nnpm test"
    );
    assert_eq!(
        CommandEnvironment::shell(ShellProfile::User, "/bin/zsh").approval_command("npm test"),
        "# shell.run profile=user shell=/bin/zsh\nnpm test"
    );
}

#[test]
fn a_tty_identity_is_distinct_from_the_same_command_without_a_tty() {
    let environment = CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh");
    let plain = environment.permission_identity("npm test");
    let tty = environment.tty_permission_identity("npm test");
    assert!(is_explicit_permission_identity(tty.as_str()));
    assert_ne!(plain.as_str(), tty.as_str());
    assert_eq!(command_from_permission_identity(tty.as_str()), "npm test");
}

#[test]
fn a_profile_is_read_back_from_the_name_it_is_written_as() {
    assert_eq!(ShellProfile::parse("clean"), Some(ShellProfile::Clean));
    assert_eq!(ShellProfile::parse("user"), Some(ShellProfile::User));
    assert_eq!(ShellProfile::parse("Clean"), None);
    assert_eq!(ShellProfile::parse("sandbox"), None);
    for profile in [ShellProfile::Clean, ShellProfile::User] {
        assert_eq!(ShellProfile::parse(profile.label()), Some(profile));
    }
}

#[test]
fn only_a_chosen_shell_is_pinned_by_the_environment() {
    assert_eq!(CommandEnvironment::Legacy.shell_path(), None);
    assert_eq!(CommandEnvironment::WorkspaceClean.shell_path(), None);
    assert_eq!(
        CommandEnvironment::shell(ShellProfile::User, "/bin/zsh").shell_path(),
        Some(Path::new("/bin/zsh"))
    );
}

#[test]
fn a_captured_command_runs_natively_unless_a_tool_says_otherwise() {
    assert_eq!(CapturedCommandHost::default(), CapturedCommandHost::Native);
}

#[test]
fn a_recorded_terminal_call_was_a_command_only_when_it_asked_to_exec() {
    assert!(is_captured_command_call(
        "terminal",
        r#"{"action":"exec","command":"printf ok"}"#
    ));
    assert!(!is_captured_command_call(
        "terminal",
        r#"{"action":"start","command":"printf ok"}"#
    ));
}

#[test]
fn a_recorded_shell_run_was_a_command_unless_it_asked_for_a_tty() {
    assert!(is_captured_command_call(
        "shell",
        r#"{"action":"run","command":"printf ok"}"#
    ));
    assert!(is_captured_command_call(
        "shell",
        r#"{"action":"run","command":"printf ok","tty":false}"#
    ));
    assert!(is_captured_command_call(
        "shell",
        r#"{"action":"run","command":"printf ok","tty":null}"#
    ));
    assert!(!is_captured_command_call(
        "shell",
        r#"{"action":"run","command":"printf ok","tty":true}"#
    ));
    assert!(!is_captured_command_call(
        "shell",
        r#"{"action":"wait","session_id":"shell-r"}"#
    ));
}

#[test]
fn a_recorded_shell_session_run_reads_like_a_shell_run() {
    assert!(is_captured_command_call(
        "shell_session",
        r#"{"action":"run","command":"printf ok","profile":"clean"}"#
    ));
    assert!(!is_captured_command_call(
        "shell_session",
        r#"{"action":"run","command":"vim","tty":true}"#
    ));
    assert!(!is_captured_command_call(
        "shell_session",
        r#"{"action":"interact","session_id":"shell-r","chars":"q"}"#
    ));
}

#[test]
fn a_tool_that_can_no_longer_be_called_still_reads_as_the_command_it_was() {
    assert!(is_captured_command_call("run_command", "{}"));
    assert!(!is_captured_command_call("read_file", "{}"));
}

#[test]
fn arguments_nobody_can_read_name_no_action_at_all() {
    assert!(!is_captured_command_call("terminal", "not-json"));
    assert!(!is_captured_command_call("terminal", r#"["exec"]"#));
    assert!(!is_captured_command_call("shell", "not-json"));
}
