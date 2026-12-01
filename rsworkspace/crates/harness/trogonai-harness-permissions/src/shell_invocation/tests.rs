use super::{
    InvalidShellError, Invocation, InvocationError, MAX_SHELL_PATH_BYTES, ShellSpec, captured_invocation,
    profile_shell, resolve, shell_environment_for_spec, shell_word, terminal_command_invocation,
};
use crate::command_effect::TargetOs;
use std::path::{Path, PathBuf};
use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};

fn executable(path: &str, clean_start: bool) -> ShellSpec {
    ShellSpec::Executable {
        path: PathBuf::from(path),
        clean_start,
    }
}

fn argv(invocation: &Invocation) -> Vec<&str> {
    invocation.argv().iter().map(String::as_str).collect()
}

#[test]
fn a_persons_own_shell_reads_their_startup_files_and_stays_interactive() {
    let bash = resolve(Some(Path::new("/bin/bash")), &ShellSpec::UserLogin, TargetOs::Linux).unwrap();
    let zsh = resolve(None, &executable("/bin/zsh", false), TargetOs::MacOs).unwrap();

    assert_eq!(argv(&bash), ["/bin/bash", "--login", "-i"]);
    assert_eq!(argv(&zsh), ["/bin/zsh", "-l", "-i"]);
}

#[test]
fn a_clean_start_says_so_rather_than_leaving_it_to_the_shell() {
    let bash = resolve(None, &executable("/usr/local/bin/bash", true), TargetOs::Linux).unwrap();
    let zsh = resolve(None, &executable("/bin/zsh", true), TargetOs::MacOs).unwrap();

    assert_eq!(argv(&bash), ["/usr/local/bin/bash", "--noprofile", "--norc", "-i"]);
    assert_eq!(argv(&zsh), ["/bin/zsh", "-f", "-i"]);
}

#[test]
fn a_shell_nobody_named_is_not_guessed_at() {
    assert_eq!(
        resolve(None, &ShellSpec::UserLogin, TargetOs::MacOs),
        Err(InvocationError::MissingLoginShell)
    );
}

#[test]
fn a_shell_named_relatively_is_a_different_program_from_place_to_place() {
    assert_eq!(
        resolve(None, &executable("zsh", false), TargetOs::MacOs),
        Err(InvocationError::RelativeShellPath)
    );
}

#[test]
fn a_shell_asked_for_by_path_is_not_substituted_for_one_trogonai_knows() {
    assert_eq!(
        resolve(None, &executable("/bin/fish", false), TargetOs::MacOs),
        Err(InvocationError::UnsupportedShell)
    );
}

#[test]
fn a_login_shell_trogonai_cannot_start_falls_back_to_the_one_the_platform_ships() {
    let on_mac = resolve(
        Some(Path::new("/opt/homebrew/bin/fish")),
        &ShellSpec::UserLogin,
        TargetOs::MacOs,
    )
    .unwrap();
    let on_linux = resolve(
        Some(Path::new("/opt/homebrew/bin/fish")),
        &ShellSpec::UserLogin,
        TargetOs::Linux,
    )
    .unwrap();

    assert_eq!(argv(&on_mac), ["/bin/zsh", "-l", "-i"]);
    assert_eq!(argv(&on_linux), ["/bin/bash", "--login", "-i"]);
}

#[test]
fn a_captured_command_runs_one_command_and_is_not_interactive() {
    let bash = captured_invocation(
        &CommandEnvironment::shell(ShellProfile::Clean, "/bin/bash"),
        "printf clean",
        TargetOs::Linux,
    )
    .unwrap();
    let zsh = captured_invocation(
        &CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh"),
        "printf clean",
        TargetOs::MacOs,
    )
    .unwrap();

    assert_eq!(
        argv(&bash),
        ["/bin/bash", "--noprofile", "--norc", "-c", "printf clean"]
    );
    assert_eq!(
        argv(&zsh),
        ["/bin/zsh", "-f", "-c", "\\builtin unsetopt equals; printf clean"]
    );
}

#[test]
fn a_captured_bash_is_told_to_read_the_aliases_it_would_otherwise_skip() {
    let bash = captured_invocation(
        &CommandEnvironment::shell(ShellProfile::User, "/bin/bash"),
        "printf user",
        TargetOs::Linux,
    )
    .unwrap();

    assert_eq!(
        argv(&bash),
        ["/bin/bash", "--login", "-O", "expand_aliases", "-c", "printf user"]
    );
}

#[test]
fn a_captured_user_zsh_keeps_interactive_startup_without_job_control() {
    let zsh = captured_invocation(
        &CommandEnvironment::shell(ShellProfile::User, "/bin/zsh"),
        "printf user",
        TargetOs::MacOs,
    )
    .unwrap();

    assert_eq!(
        argv(&zsh),
        [
            "/bin/zsh",
            "-l",
            "-i",
            "+m",
            "-c",
            "\\builtin trap - TERM; \\builtin unsetopt equals; printf user"
        ]
    );
}

#[test]
fn a_terminal_user_zsh_keeps_interactive_job_control() {
    let zsh = terminal_command_invocation(
        &CommandEnvironment::shell(ShellProfile::User, "/bin/zsh"),
        "printf user",
        TargetOs::MacOs,
    )
    .unwrap();

    assert_eq!(
        argv(&zsh),
        [
            "/bin/zsh",
            "-l",
            "-i",
            "-c",
            "\\builtin trap - TERM; \\builtin unsetopt equals; printf user"
        ]
    );
}

#[test]
fn terminal_and_captured_modes_preserve_clean_and_bash_invocations() {
    for (profile, path, target_os) in [
        (ShellProfile::Clean, "/bin/bash", TargetOs::Linux),
        (ShellProfile::Clean, "/bin/zsh", TargetOs::MacOs),
        (ShellProfile::User, "/bin/bash", TargetOs::Linux),
    ] {
        let environment = CommandEnvironment::shell(profile, path);
        assert_eq!(
            terminal_command_invocation(&environment, "printf unchanged", target_os),
            captured_invocation(&environment, "printf unchanged", target_os),
            "{profile:?} {path}"
        );
    }
}

#[test]
fn only_the_persons_own_zsh_has_a_term_trap_left_over_to_clear() {
    let clean = captured_invocation(
        &CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh"),
        "kill -TERM $$",
        TargetOs::MacOs,
    )
    .unwrap();
    let bash = captured_invocation(
        &CommandEnvironment::shell(ShellProfile::User, "/bin/bash"),
        "kill -TERM $$",
        TargetOs::Linux,
    )
    .unwrap();

    assert_eq!(clean.argv().last().unwrap(), "\\builtin unsetopt equals; kill -TERM $$");
    assert_eq!(bash.argv().last().unwrap(), "kill -TERM $$");
}

#[test]
fn a_shell_asked_for_by_name_is_the_persons_own_unless_it_was_asked_for_clean() {
    let login =
        shell_environment_for_spec(Some(Path::new("/bin/zsh")), &ShellSpec::UserLogin, TargetOs::MacOs).unwrap();
    let named = shell_environment_for_spec(None, &executable("/bin/bash", false), TargetOs::Linux).unwrap();
    let named_clean = shell_environment_for_spec(None, &executable("/bin/bash", true), TargetOs::Linux).unwrap();

    assert_eq!(login, CommandEnvironment::shell(ShellProfile::User, "/bin/zsh"));
    assert_eq!(named, CommandEnvironment::shell(ShellProfile::User, "/bin/bash"));
    assert_eq!(named_clean, CommandEnvironment::shell(ShellProfile::Clean, "/bin/bash"));
}

#[test]
fn a_shell_a_caller_named_badly_is_refused_rather_than_approved() {
    assert_eq!(
        shell_environment_for_spec(None, &executable("zsh", false), TargetOs::MacOs),
        Err(InvocationError::RelativeShellPath)
    );
    assert_eq!(
        shell_environment_for_spec(None, &executable("/bin/fish", false), TargetOs::MacOs),
        Err(InvocationError::UnsupportedShell)
    );
}

#[test]
fn an_environment_that_is_not_a_shell_starts_no_shell() {
    assert_eq!(
        captured_invocation(&CommandEnvironment::Legacy, "printf hi", TargetOs::MacOs),
        Err(InvocationError::UnsupportedShell)
    );
    assert_eq!(
        captured_invocation(&CommandEnvironment::WorkspaceClean, "printf hi", TargetOs::MacOs),
        Err(InvocationError::UnsupportedShell)
    );
}

#[test]
fn every_word_shown_to_a_person_is_quoted_including_the_ones_that_need_it() {
    let invocation = captured_invocation(
        &CommandEnvironment::shell(ShellProfile::Clean, "/bin/zsh"),
        "printf '%s' ok",
        TargetOs::MacOs,
    )
    .unwrap();

    assert_eq!(
        invocation.command_line(),
        "'/bin/zsh' '-f' '-c' '\\builtin unsetopt equals; printf '\"'\"'%s'\"'\"' ok'"
    );
}

#[test]
fn a_word_with_nothing_to_quote_is_quoted_anyway() {
    assert_eq!(shell_word("ok"), "'ok'");
    assert_eq!(shell_word(""), "''");
    assert_eq!(shell_word("a b"), "'a b'");
}

#[test]
fn asking_for_ones_own_environment_keeps_meaning_ones_own_shell() {
    assert_eq!(
        profile_shell(None, ShellProfile::User, TargetOs::MacOs),
        Ok(ShellSpec::UserLogin)
    );
    assert_eq!(
        profile_shell(Some(Path::new("/bin/zsh")), ShellProfile::User, TargetOs::MacOs),
        Ok(ShellSpec::UserLogin)
    );
}

#[test]
fn a_shell_trogonai_chose_is_named_rather_than_called_the_persons_own() {
    assert_eq!(
        profile_shell(Some(Path::new("/usr/bin/fish")), ShellProfile::User, TargetOs::MacOs),
        Ok(executable("/bin/zsh", false))
    );
}

#[test]
fn a_clean_profile_names_the_shell_and_says_to_skip_the_startup_files() {
    assert_eq!(
        profile_shell(Some(Path::new("/bin/bash")), ShellProfile::Clean, TargetOs::Linux),
        Ok(executable("/bin/bash", true))
    );
}

#[test]
fn a_profile_with_no_shell_to_settle_settles_nothing() {
    assert_eq!(
        profile_shell(None, ShellProfile::Clean, TargetOs::MacOs),
        Err(InvocationError::MissingLoginShell)
    );
}

#[test]
fn text_that_is_not_a_path_does_not_become_a_shell() {
    assert_eq!(ShellSpec::executable("", false), Err(InvalidShellError));
    assert_eq!(ShellSpec::executable("/bin/z\0sh", false), Err(InvalidShellError));
    assert_eq!(
        ShellSpec::executable("/".repeat(MAX_SHELL_PATH_BYTES + 1), false),
        Err(InvalidShellError)
    );
    assert_eq!(
        ShellSpec::executable("/bin/zsh", true),
        Ok(executable("/bin/zsh", true))
    );
}
